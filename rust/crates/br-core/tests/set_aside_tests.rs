// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Damaged keyframe month files are set aside; files that only look unreadable stay.

mod common;

use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use br_contracts::{DataPaths, PurgeScope, Settings};
use br_core::EncryptedStore;
use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use common::{TempStore, screen};

struct Month {
    t: TempStore,
    file: PathBuf,
    first: String,
    now: DateTime<Utc>,
}

fn month() -> Month {
    let t = TempStore::new();
    let now = Utc::now();
    let mut first = String::new();
    for i in 0..40 {
        let mut c = screen(now + Duration::milliseconds(i), "a.exe", "A", true);
        c.image = vec![i as u8 + 1; 3000];
        (c.text, c.ocr_rev) = (Some("words".to_string()), Some("cur".to_string()));
        let id = t.store().add_screen_capture(&c).unwrap();
        t.store().settle_without_vector(&id).unwrap();
        if i == 0 {
            first = id;
        }
    }
    let file = DataPaths::keyframes_dir(t.home.path()).join(format!("{}.db", now.format("%Y-%m")));
    Month { t, file, first, now }
}

impl Month {
    fn change(&mut self, edit: impl FnOnce(&mut Vec<u8>)) {
        self.t.close();
        let mut data = fs::read(&self.file).unwrap();
        assert!(data.len() >= 2 * 4096);
        edit(&mut data);
        fs::write(&self.file, data).unwrap();
        self.t.reopen();
    }

    fn set_aside(&self) -> Vec<PathBuf> {
        fs::read_dir(self.file.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                name.contains(".damaged-") && name.ends_with(".db")
            })
            .collect()
    }

    fn add(&self) -> Result<String, String> {
        let c = screen(self.now + Duration::seconds(1), "b.exe", "B", true);
        let id = self.t.store().add_screen_capture(&c).map_err(|e| e.to_string())?;
        self.t.store().settle_without_vector(&id).unwrap();
        Ok(id)
    }
}

#[test]
fn a_damaged_month_file_no_longer_stops_capture() {
    let _why = br_testwhy::why!("sweep21 C4: with a damaged keyframe file of the current month every new capture failed until the month ended; the file is set aside, never deleted, and a new one is started");
    type Edit = fn(&mut Vec<u8>);
    let edits: [(&str, Edit); 4] = [
        ("all overwritten", |d| d.fill(7)),
        ("first page empty", |d| d[..4096].fill(0)),
        ("first page changed", |d| d[100..2000].iter_mut().for_each(|b| *b ^= 0x55)),
        ("table page changed", |d| d[2 * 4096 + 100..2 * 4096 + 2000].iter_mut().for_each(|b| *b ^= 0x55)),
    ];
    for (what, edit) in edits {
        let mut m = month();
        m.change(edit);
        let damaged = fs::read(&m.file).unwrap();
        let id = m.add().unwrap_or_else(|e| panic!("{what}: {e}"));
        let aside = m.set_aside();
        assert_eq!(1, aside.len(), "{what}");
        assert_eq!(damaged, fs::read(&aside[0]).unwrap(), "{what}: kept as it was");
        assert!(m.t.store().get_keyframe(&id).unwrap().is_some(), "{what}");
        assert!(m.t.store().get_keyframe(&m.first).unwrap().is_none(), "{what}");
        assert!(m.t.store().get(&m.first).unwrap().is_some(), "{what}: the text stays");
        m.add().unwrap();
        m.t.store().run_maintenance(&Settings::default(), true).unwrap();
        assert_eq!(1, m.set_aside().len(), "{what}: once");
    }
}

#[test]
fn a_month_file_that_is_not_proven_damaged_keeps_its_images() {
    let _why = br_testwhy::why!("sweep21 C4: a month file that is locked must not be moved, its images are fine. One of another key, or with a random start, stopped every new capture of the month (C4 rest); it keeps its bytes under another name, no purge of single captures deletes it, and the purge says that images are left");
    let mut m = month();
    m.t.close();
    m.t.reopen();
    {
        let _held = OpenOptions::new().read(true).share_mode(0).open(&m.file).unwrap();
        assert!(m.add().is_err());
    }
    assert!(m.set_aside().is_empty());
    m.add().unwrap();

    let other = common::TempHome::new(None);
    {
        let s = EncryptedStore::open(other.path(), || vec![9u8; 32], None).unwrap();
        s.add_screen_capture(&screen(m.now, "a.exe", "A", true)).unwrap();
        s.close();
    }
    let foreign = fs::read(DataPaths::keyframes_dir(other.path()).join(m.file.file_name().unwrap())).unwrap();
    m.change(|d| d.clone_from(&foreign));
    let before = m.t.store().get_storage_use().unwrap().file_bytes;
    assert!(before > foreign.len() as i64, "one unreadable month does not hide the rest");
    let kept = |m: &Month| -> Vec<Vec<u8>> {
        fs::read_dir(m.file.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".unreadable-"))
            .map(|e| fs::read(e.path()).unwrap())
            .collect()
    };
    let new = m.add().unwrap();
    assert_eq!(vec![foreign], kept(&m));
    let on_disk: u64 = fs::read_dir(m.file.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().ends_with("-shm"))
        .map(|e| fs::metadata(e.path()).unwrap().len())
        .sum();
    assert_eq!(on_disk as i64, m.t.store().stats().unwrap().thumb_bytes, "R8: a file set aside still counts for the size");
    assert_eq!(m.t.store().stats().unwrap().bytes, m.t.store().get_storage_use().unwrap().file_bytes, "R8: and for the limit");
    m.t.store().purge(&PurgeScope::for_id(&new)).unwrap();
    let res = m.t.store().purge(&PurgeScope::for_id(&m.first));
    assert!(matches!(res, Err(br_core::StoreError::ImagesLeft { rows: 1, .. })), "{res:?}");
    m.t.store().run_maintenance(&Settings::default(), true).unwrap();
    assert_eq!(1, kept(&m).len());

    let mut m = month();
    m.change(|d| {
        let mut x = 1u32;
        d.iter_mut().for_each(|b| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *b = (x >> 24) as u8;
        });
    });
    m.add().unwrap();
    assert_eq!(1, kept(&m).len());
    assert!(m.set_aside().is_empty());
}

#[test]
fn a_file_set_aside_goes_with_its_captures() {
    let _why = br_testwhy::why!("sweep21 C4: images in a damaged file cannot be deleted one by one, so deleting a capture that is in it takes the file, and it does not outlive its captures; newer captures do not touch it");
    let id_scope = |id: &str| PurgeScope { kind: "id".into(), from: None, to: None, app: None, site: None, id: Some(id.into()) };
    let mut m = month();
    m.change(|d| d.fill(7));
    let new = m.add().unwrap();
    m.add().unwrap();
    m.t.store().purge(&id_scope(&new)).unwrap();
    m.t.store().run_maintenance(&Settings::default(), true).unwrap();
    assert_eq!(1, m.set_aside().len());
    m.t.store().purge(&id_scope(&m.first)).unwrap();
    assert!(m.set_aside().is_empty());

    let mut m = month();
    m.change(|d| d.fill(7));
    m.add().unwrap();
    assert_eq!(1, m.set_aside().len());
    let later = Utc::now() + Duration::seconds(1);
    m.t.store().delete_images_left_in(m.now, later).unwrap();
    assert_eq!(1, m.set_aside().len(), "a purge made after it was set aside looks at its captures itself");
    m.t.store().delete_images_left_in(m.now, m.now).unwrap();
    assert!(m.set_aside().is_empty(), "the retry of a purge made before that takes the file");

    let mut m = month();
    m.change(|d| d.fill(7));
    m.add().unwrap();
    assert_eq!(1, m.set_aside().len());
    while m.t.store().delete_for_space(500).unwrap() > 0 {}
    m.t.store().run_maintenance(&Settings::default(), true).unwrap();
    assert!(m.set_aside().is_empty());
}

#[test]
fn making_room_removes_the_file_set_aside_with_its_last_capture() {
    let _why = br_testwhy::why!("r-s21c R2: a damaged file stayed until the hourly maintenance, so a storage check deleted its captures, gained nothing and went on with newer history; the file goes with the last capture that can have an image in it");
    let mut m = month();
    m.change(|d| d.fill(7));
    m.add().unwrap();
    assert_eq!(40, m.t.store().delete_for_space(40).unwrap());
    assert!(m.set_aside().is_empty(), "the capture that is left came after the file was set aside");
}

impl Month {
    fn scramble(&mut self) {
        self.change(|d| {
            let mut x = 1u32;
            d.iter_mut().for_each(|b| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = (x >> 24) as u8;
            });
        });
    }

    fn named(&self, mark: &str) -> usize {
        fs::read_dir(self.file.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(mark))
            .count()
    }
}

#[test]
fn making_room_does_not_delete_captures_made_after_an_unreadable_file_st1() {
    let _why = br_testwhy::why!("ST-1: files set aside count for the size limit, but one stayed while the month had any capture, so a storage check freed nothing and went on into the captures taken afterwards; the file goes with the last capture made before it was set aside");
    let mut m = month();
    m.scramble();
    let new = m.add().unwrap();
    let before = m.t.store().get_storage_use().unwrap().file_bytes;
    assert_eq!(1, m.named(".unreadable-"));
    assert_eq!(40, m.t.store().delete_for_space(40).unwrap());
    assert_eq!(0, m.named(".unreadable-"));
    assert!(m.t.store().get_storage_use().unwrap().file_bytes < before);
    assert!(m.t.store().get_keyframe(&new).unwrap().is_some());
}

#[test]
fn a_purge_of_all_its_captures_takes_an_unreadable_file_st2() {
    let _why = br_testwhy::why!("ST-2: an unreadable month file outlived a delete that covered all its captures, because one newer capture of the month kept it, and the user read that BetterRecall tries again within the hour; it goes in the same delete, and a delete of only some of its captures says so with its own text");
    for bulk in [false, true] {
        let mut m = month();
        let rows = if bulk { 1100 } else { 0 };
        for i in 0..rows {
            let c = screen(m.now + Duration::milliseconds(100 + i), "a.exe", "A", true);
            m.t.store().add_screen_capture(&c).unwrap();
        }
        let other = m.t.store().add_screen_capture(&screen(m.now, "c.exe", "C", true)).unwrap();
        m.scramble();
        let new = m.add().unwrap();
        assert_eq!(1, m.named(".unreadable-"));
        match m.t.store().purge(&PurgeScope::for_app("a.exe")) {
            Err(br_core::StoreError::ImagesLeft { rows: n, images: 0, unreadable: true, .. }) => assert_eq!(40 + rows as usize, n),
            r => panic!("bulk {bulk}: {r:?}"),
        }
        assert_eq!(1, m.named(".unreadable-"), "another capture has its image in it");
        m.t.store().purge(&PurgeScope::for_id(&other)).unwrap();
        assert_eq!(0, m.named(".unreadable-"), "bulk {bulk}");
        assert!(m.t.store().get_keyframe(&new).unwrap().is_some());

        let mut m = month();
        for i in 0..rows {
            let c = screen(m.now + Duration::milliseconds(100 + i), "a.exe", "A", true);
            m.t.store().add_screen_capture(&c).unwrap();
        }
        m.scramble();
        let new = m.add().unwrap();
        assert_eq!(40 + rows as usize, m.t.store().purge(&PurgeScope::for_app("a.exe")).unwrap(), "bulk {bulk}");
        assert_eq!(0, m.named(".unreadable-"), "bulk {bulk}");
        assert!(m.t.store().get_keyframe(&new).unwrap().is_some());
    }
    let text = br_core::CommandProcessor::images_left_text(0, true);
    assert!(!text.contains("within the hour"), "{text}");
}

#[test]
fn a_reused_row_number_does_not_keep_a_file_set_aside_st2() {
    let _why = br_testwhy::why!("ST-2: SQLite gives the highest row number again after its row was deleted, so a new capture could look like one from before the file was set aside and keep it; the file goes in the step that deletes the last row");
    let mut m = month();
    m.scramble();
    let new = m.add().unwrap();
    m.t.store().purge(&PurgeScope::for_id(&new)).unwrap();
    let c = common::raw_conn(&m.t);
    let ids: Vec<String> = (1..=40)
        .map(|rid| c.query_scalar_string(&format!("SELECT id FROM captures WHERE rid={rid}"), &[]).unwrap().unwrap())
        .collect();
    drop(c);
    for id in &ids {
        assert_eq!(1, m.named(".unreadable-"));
        m.t.store().drop_capture(id, "test").unwrap();
    }
    assert_eq!(0, m.named(".unreadable-"));
    m.add().unwrap();
}

#[test]
fn a_month_file_that_opens_again_gives_its_images_back_st5() {
    let _why = br_testwhy::why!("ST-5: a month file that the key did not open for a while was set aside and never tried again, so its images were gone although the file was fine; the images go back to the captures that still exist, once, and never to a capture made afterwards or deleted meanwhile");
    let mut m = month();
    let second = m.t.store().add_screen_capture(&screen(m.now + Duration::milliseconds(50), "c.exe", "C", true)).unwrap();
    m.t.store().settle_without_vector(&second).unwrap();
    m.t.close();
    let good = fs::read(&m.file).unwrap();
    m.t.reopen();
    m.scramble();
    let new = m.add().unwrap();
    let image = |m: &Month, id: &str| m.t.store().get_keyframe(id).unwrap().map(|k| k.bytes);
    let own = image(&m, &new).unwrap();
    let res = m.t.store().purge(&PurgeScope::for_id(&second));
    assert!(matches!(res, Err(br_core::StoreError::ImagesLeft { unreadable: true, .. })), "{res:?}");
    let aside = fs::read_dir(m.file.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().contains(".unreadable-") && p.to_string_lossy().ends_with(".db"))
        .unwrap();
    let mut s = Settings::default();
    s.storage.min_free_gb = 0;
    m.t.store().run_maintenance(&s, true).unwrap();
    assert!(aside.exists() && image(&m, &m.first).is_none(), "not readable yet");

    fs::write(&aside, &good).unwrap();
    s.storage.max_gb = 0;
    m.t.store().run_maintenance(&s, true).unwrap();
    assert!(aside.exists(), "no room: it waits, nothing is deleted for it");
    s.storage.max_gb = 20;
    for again in [false, true] {
        if again {
            fs::write(&aside, &good).unwrap();
        }
        m.t.store().run_maintenance(&s, true).unwrap();
        assert_eq!(0, m.named(".unreadable-"), "again {again}");
        assert_eq!(Some(vec![1u8; 3000]), image(&m, &m.first));
        assert_eq!(Some(own.clone()), image(&m, &new));
        assert_eq!(41, m.t.store().keyframe_count_for_test().unwrap(), "40 are back, one is new, the deleted one stays deleted");
    }
    assert_eq!(41, m.t.store().stats().unwrap().rows);
}

impl Month {
    fn aside_file(&self) -> PathBuf {
        fs::read_dir(self.file.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.to_string_lossy().contains(".unreadable-") && p.to_string_lossy().ends_with(".db"))
            .unwrap()
    }

    fn put_aside(&mut self) -> Vec<u8> {
        self.t.close();
        let good = fs::read(&self.file).unwrap();
        self.t.reopen();
        self.scramble();
        self.add().unwrap();
        good
    }

    fn come_back(&self, data: &[u8]) {
        fs::write(self.aside_file(), data).unwrap();
        let mut s = Settings::default();
        s.storage.min_free_gb = 0;
        self.t.store().run_maintenance(&s, true).unwrap();
    }
}

#[test]
fn embedding_jobs_while_a_month_is_aside_lose_no_image() {
    let _why = br_testwhy::why!("review of 11959f0a: embedding jobs that ran while a month file was set aside found no image and marked the captures as ones without an image; when the file could be read again nothing was copied and it was deleted, so all its images were lost. The jobs wait for the file, and a capture marked that way before the fix gets its image back too");
    for marked_before in [false, true] {
        let mut m = month();
        let good = m.put_aside();
        if marked_before {
            common::raw_conn(&m.t).execute("UPDATE captures SET has_keyframe=0 WHERE rid<=40", &[]).unwrap();
        } else {
            assert!(m.t.store().queue_vectorless_screens().unwrap() >= 40);
            let jobs = m.t.store().take_pending_embeddings(100).unwrap();
            assert_eq!(1, jobs.len(), "only the capture made afterwards has its image");
            assert_eq!(0, m.t.store().readable_embedding_count().unwrap() - 1);
        }
        m.come_back(&good);
        assert_eq!(0, m.named(".unreadable-"));
        assert_eq!(41, m.t.store().keyframe_count_for_test().unwrap(), "marked before: {marked_before}");
        assert_eq!(Some(vec![1u8; 3000]), m.t.store().get_keyframe(&m.first).unwrap().map(|k| k.bytes));
        assert!(m.t.store().take_pending_embeddings(100).unwrap().len() >= 40, "their jobs run now");
    }
}

#[test]
fn an_unread_screen_that_comes_back_is_not_shown_before_it_is_read() {
    let _why = br_testwhy::why!("review of 11959f0a: while its month was set aside an unread screen was marked as one that text recognition cannot read; its picture came back unredacted and was never read again. It waits for the file, comes back hidden, is offered for reading, and is shown once it was read");
    for marked_before in [false, true] {
        let mut m = month();
        common::raw_conn(&m.t)
            .execute("UPDATE captures SET text=NULL, ocr_rev='unread' WHERE rid=1", &[])
            .unwrap();
        let unread = |m: &Month| -> Vec<String> {
            m.t.store().stale_ocr_batch("cur", 100).unwrap().into_iter().filter(|r| r.unread).map(|r| r.id).collect()
        };
        let good = m.put_aside();
        assert!(!unread(&m).contains(&m.first));
        assert!(matches!(m.t.store().get_keyframe_to_read(&m.first), Err(br_core::StoreError::ImagesUnreadable)));
        if marked_before {
            m.t.store().mark_ocr_rev(1, &m.first, "unread/cur").unwrap();
        }
        m.come_back(&good);
        let shown = |m: &Month| m.t.store().get_keyframe(&m.first).unwrap().is_some();
        assert!(!shown(&m));
        assert!(m.t.store().get_keyframe_to_read(&m.first).unwrap().is_some());
        assert!(unread(&m).contains(&m.first));
        m.t.store().mark_ocr_rev(1, &m.first, "unread/cur").unwrap();
        assert!(!shown(&m), "reading failed: it stays hidden");
        assert!(!unread(&m).contains(&m.first), "and is not tried again with the same model");
        m.t.store().replace_capture_text(1, &m.first, "read", "cur", false).unwrap();
        assert!(shown(&m));
    }
}

#[test]
fn an_image_of_a_deleted_capture_does_not_go_to_a_new_one() {
    let _why = br_testwhy::why!("review of 11959f0a: the copy looked only at the time of a capture, so with the clock set back a new capture with the row number of a deleted one got the deleted image; the row number must also be one from before the file was set aside");
    let mut m = month();
    let good = m.put_aside();
    let c = common::raw_conn(&m.t);
    let aside = m.aside_file();
    let name = aside.file_name().unwrap().to_string_lossy().replacen(".unreadable-40-", ".unreadable-39-", 1);
    drop(c);
    let to = aside.with_file_name(name);
    fs::rename(&aside, &to).unwrap();
    m.come_back(&good);
    assert_eq!(40, m.t.store().keyframe_count_for_test().unwrap(), "39 are back, one is new, row 40 gets nothing");
}

#[test]
fn a_bad_page_stops_only_its_own_images() {
    let _why = br_testwhy::why!("review of 11959f0a: one page that cannot be read stopped the rest of the month at every run; the other images come back, the file stays for the ones that are left, and the run does not fail");
    let mut m = month();
    common::raw_conn(&m.t)
        .execute("UPDATE captures SET text=NULL, ocr_rev='unread' WHERE rid IN (1, 40)", &[])
        .unwrap();
    let mut good = m.put_aside();
    let page = good.len() / 4096 / 2;
    good[page * 4096 + 200..page * 4096 + 900].iter_mut().for_each(|b| *b ^= 0x55);
    let live = fs::metadata(&m.file).unwrap().len() as i64;
    m.t.store().queue_vectorless_screens().unwrap();
    assert_eq!(1, m.t.store().stats().unwrap().pending_embeddings, "re-check 3: jobs that wait for the file are no queue");
    for run in 0..2 {
        m.come_back(&good);
        if run == 0 {
            let back = m.t.store().keyframe_count_for_test().unwrap() as usize;
            let jobs = m.t.store().take_pending_embeddings(100).unwrap().len();
            assert_eq!(back, jobs, "re-check 1: one bad page left every capture of the month without its job");
            let unread = m.t.store().stale_ocr_batch("cur", 100).unwrap().iter().filter(|r| r.unread).count();
            assert_eq!(3, unread, "and its two unread screens hidden and never offered for reading; the third one was taken afterwards");
        }
        let used = m.t.store().stats().unwrap().thumb_bytes;
        let now = fs::metadata(&m.file).unwrap().len() as i64;
        assert!(now > live && used < now + good.len() as i64 / 2, "re-check 2: images that are back do not count twice, {used} {now}");
        let there = m.t.store().keyframe_count_for_test().unwrap();
        assert!((36..41).contains(&there), "{there}");
        assert_eq!(1, fs::read_dir(m.file.parent().unwrap()).unwrap().flatten().filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.contains(".unreadable-") && n.ends_with(".db")
        }).count());
    }
    assert!(m.t.store().take_images_lost().is_empty());
    let c = common::raw_conn(&m.t);
    let rest = c.query_scalar_string("SELECT v FROM meta WHERE k='set_aside_rest'", &[]).unwrap().unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&rest).unwrap();
    for r in v.as_object_mut().unwrap().values_mut() {
        r[0] = (r[0].as_i64().unwrap() - 25 * 3_600_000).into();
    }
    c.execute(&format!("UPDATE meta SET v='{v}' WHERE k='set_aside_rest'"), &[]).unwrap();
    drop(c);
    let there = m.t.store().keyframe_count_for_test().unwrap();
    {
        let _held = OpenOptions::new().read(true).share_mode(0).open(m.aside_file()).unwrap();
        let _ = m.t.store().run_maintenance(&Settings::default(), true);
        assert!(m.t.store().take_images_lost().is_empty(), "a locked file is not a damaged one");
    }
    m.come_back(&good);
    assert_eq!(0, m.named(".unreadable-"), "damaged in every run over a day: the file goes");
    assert_eq!(there, m.t.store().keyframe_count_for_test().unwrap());
    assert_eq!(vec![(m.now.format("%Y-%m").to_string(), 41 - there as usize)], m.t.store().take_images_lost());
}

#[test]
fn a_month_file_set_aside_is_told_once_st5() {
    let _why = br_testwhy::why!("ST-5: when a month file was set aside its images disappeared from the app and only the log said so; the agent asks for such months and tells the user once for each file");
    let mut m = month();
    assert!(m.t.store().take_months_set_aside().is_empty());
    m.scramble();
    m.add().unwrap();
    m.add().unwrap();
    assert_eq!(vec![m.now.format("%Y-%m").to_string()], m.t.store().take_months_set_aside());
    m.t.store().run_maintenance(&Settings::default(), true).unwrap();
    m.t.close();
    m.t.reopen();
    m.add().unwrap();
    assert!(m.t.store().take_months_set_aside().is_empty());
}

#[test]
fn the_retry_of_a_panic_delete_sees_an_unreadable_file_set_aside_before_it_st3() {
    let _why = br_testwhy::why!("ST-3: the retry of a panic delete looked only at files set aside after its window, so with an unreadable file set aside inside the window it told the user that the minutes are deleted while their images were still there; it fails until that file is gone");
    let mut m = month();
    m.scramble();
    m.add().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let (from, to) = (m.now + Duration::milliseconds(20), Utc::now());
    let res = m.t.store().purge(&PurgeScope::range(from, to));
    assert!(matches!(res, Err(br_core::StoreError::ImagesLeft { unreadable: true, .. })), "{res:?}");
    assert!(m.t.store().delete_images_left_in(from, to).is_err());
    let later = Utc::now() + Duration::seconds(5);
    m.t.store().delete_images_left_in(later, later).unwrap();
    m.t.store().purge(&PurgeScope::for_app("a.exe")).unwrap();
    m.t.store().delete_images_left_in(from, to).unwrap();
}

#[test]
fn a_log_moved_away_goes_with_a_purge_of_its_captures_st4() {
    let _why = br_testwhy::why!("ST-4: the write-ahead log of another month file was moved away under a name that no delete matched, so deleting a capture reported success while its image stayed in that log; the name says which captures it may hold");
    let mut m = month();
    m.t.close();
    let wal = PathBuf::from(format!("{}-wal", m.file.display()));
    let other = common::TempHome::new(None);
    let s = EncryptedStore::open(other.path(), || vec![9u8; 32], None).unwrap();
    s.add_screen_capture(&screen(m.now, "a.exe", "A", true)).unwrap();
    fs::copy(DataPaths::keyframes_dir(other.path()).join(wal.file_name().unwrap()), &wal).unwrap();
    s.close();
    m.t.reopen();
    let new = m.add().unwrap();
    assert!(m.named(".damaged-") > 0);
    m.t.store().run_maintenance(&Settings::default(), true).unwrap();
    m.t.store().purge(&PurgeScope::for_id(&new)).unwrap();
    assert!(m.named(".damaged-") > 0, "a newer capture has nothing in it");
    m.t.store().purge(&PurgeScope::for_id(&m.first)).unwrap();
    assert_eq!(0, m.named(".damaged-"));
}

#[test]
fn a_purge_that_could_not_delete_the_file_set_aside_is_not_done() {
    let _why = br_testwhy::why!("r-s21c R4: a panic delete that found the damaged file held by another program said on its retry that everything is deleted while the file was still there; the file is written down and every retry fails until it is gone, also after a restart");
    let mut m = month();
    m.change(|d| d.fill(7));
    m.add().unwrap();
    let held = OpenOptions::new().read(true).share_mode(1).open(&m.set_aside()[0]).unwrap();
    let (from, to) = (m.now - Duration::minutes(5), Utc::now() + Duration::seconds(2));
    let res = m.t.store().purge(&PurgeScope::range(from, to));
    assert!(matches!(res, Err(br_core::StoreError::ImagesLeft { rows: 41, .. })), "{res:?}");
    assert!(m.t.store().delete_images_left_in(from, to).is_err());
    m.t.close();
    m.t.reopen();
    assert!(m.t.store().delete_images_left_in(from, to).is_err());
    assert_eq!(1, m.set_aside().len());
    drop(held);
    m.t.store().delete_images_left_in(from, to).unwrap();
    assert!(m.set_aside().is_empty());
}

#[test]
fn a_write_ahead_log_left_of_a_file_set_aside_is_deleted_too() {
    let _why = br_testwhy::why!("r-s21c R6: the -wal and -shm of a damaged month file hold images; when only the main file was gone they were never listed, so no purge deleted them");
    let mut m = month();
    m.change(|d| d.fill(7));
    m.add().unwrap();
    let main = m.set_aside().remove(0);
    let left = ["-wal", "-shm"].map(|s| PathBuf::from(format!("{}{s}", main.display())));
    for f in &left {
        fs::write(f, [1u8]).unwrap();
    }
    fs::remove_file(&main).unwrap();
    m.t.store().run_maintenance(&Settings::default(), true).unwrap();
    assert!(left.iter().all(|f| f.exists()), "its captures are still there");
    m.t.store().purge(&PurgeScope::for_app("a.exe")).unwrap();
    assert!(!left.iter().any(|f| f.exists()));
}

#[test]
fn a_month_file_cut_below_one_page_does_not_stop_capture() {
    let _why = br_testwhy::why!("r-s21c R7: a keyframe file shorter than one page can hold no image, but it was not seen as damaged, so every new capture failed until the month ended");
    for len in [1, 22, 4095] {
        let mut m = month();
        m.change(|d| d.truncate(len));
        let id = m.add().unwrap_or_else(|e| panic!("{len}: {e}"));
        assert!(m.t.store().get_keyframe(&id).unwrap().is_some(), "{len}");
        assert_eq!(1, m.set_aside().len(), "{len}");
    }
}

#[test]
fn a_busy_month_file_is_waited_for_once_per_run_s22() {
    let _why = br_testwhy::why!("s22: retention (250 rows a slice) and the rest of a stopped purge waited 5 s for a busy month file in every slice, with the write lock held; the months that failed are kept for the whole run and their images go with a later sweep");
    let wait = |stopped: bool| {
        let t = TempStore::new();
        let ts = Utc::now() - Duration::days(if stopped { 1 } else { 40 });
        let rows = if stopped { 2000 } else { 1000 };
        for i in 0..rows {
            t.store().add_screen_capture(&screen(ts + Duration::milliseconds(i), "a.exe", "A", true)).unwrap();
        }
        if stopped {
            common::raw_conn(&t).exec_batch("CREATE TRIGGER stop BEFORE DELETE ON captures BEGIN SELECT RAISE(ABORT, 'stop'); END").unwrap();
            assert!(t.store().purge(&PurgeScope::for_app("a.exe")).is_err());
            common::raw_conn(&t).exec_batch("DROP TRIGGER stop").unwrap();
        }
        let c = common::raw_file(&t, &DataPaths::keyframes_dir(t.home.path()).join(format!("{}.db", ts.format("%Y-%m"))));
        c.exec_batch("BEGIN IMMEDIATE").unwrap();
        let mut set = Settings::default();
        set.retention.days = 30;
        let from = std::time::Instant::now();
        let stop = AtomicBool::new(false);
        std::thread::scope(|sc| {
            sc.spawn(|| {
                while t.store().pending_embedding_count().unwrap() > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                stop.store(true, Ordering::Release);
            });
            t.store().run_maintenance_cancellable(&set, true, Some(&stop)).unwrap();
        });
        let took = from.elapsed();
        c.exec_batch("ROLLBACK").unwrap();
        drop(c);
        t.store().run_maintenance(&set, true).unwrap();
        assert_eq!(0, t.store().keyframe_count_for_test().unwrap());
        took
    };
    std::thread::scope(|sc| {
        let runs = [false, true].map(|stopped| sc.spawn(move || wait(stopped)));
        let took = runs.map(|r| r.join().unwrap());
        assert!(took.iter().all(|t| t.as_secs() < 16), "{took:?}");
    });
}

#[test]
fn a_file_set_aside_while_a_purge_waits_goes_with_its_rows_s22_s2() {
    let _why = br_testwhy::why!("s22 S2: a month file that was found damaged after a purge had stopped was set aside, and the maintenance then deleted the rows and reported success while the purged images stayed in that file; every slice looks for such files before its rows go, and one that is held is written down and reported");
    for held in [false, true] {
        let mut m = month();
        for i in 0..1100 {
            let mut c = screen(m.now + Duration::milliseconds(100 + i), "b.exe", "B", true);
            c.image = vec![1; 3000];
            m.t.store().add_screen_capture(&c).unwrap();
        }
        common::raw_conn(&m.t)
            .exec_batch("CREATE TRIGGER stop BEFORE DELETE ON captures WHEN old.app = 'b.exe' BEGIN SELECT RAISE(ABORT, 'stop'); END")
            .unwrap();
        let res = m.t.store().purge(&PurgeScope::for_app("b.exe"));
        assert!(matches!(res, Err(br_core::StoreError::PurgePending)), "{res:?}");
        common::raw_conn(&m.t).exec_batch("CREATE TABLE later AS SELECT * FROM purge_left; DELETE FROM purge_left").unwrap();
        m.change(|d| d[100..2000].iter_mut().for_each(|b| *b ^= 0x55));
        m.t.store().add_screen_capture(&screen(Utc::now(), "c.exe", "C", true)).unwrap();
        common::raw_conn(&m.t).exec_batch("INSERT INTO purge_left SELECT * FROM later").unwrap();
        let aside = m.set_aside();
        assert_eq!(1, aside.len());
        common::raw_conn(&m.t).exec_batch("DROP TRIGGER stop").unwrap();
        let hold = held.then(|| OpenOptions::new().read(true).share_mode(1).open(&aside[0]).unwrap());
        if held {
            let full = "CREATE TRIGGER full BEFORE INSERT ON meta WHEN new.k = 'set_aside_left' BEGIN SELECT RAISE(ABORT, 'disk full'); END";
            common::raw_conn(&m.t).exec_batch(full).unwrap();
            let _ = m.t.store().run_maintenance(&Settings::default(), true);
            assert_eq!(1100, m.t.store().count_purge(&PurgeScope::for_app("b.exe")).unwrap(), "rows stay when the held file cannot be written down");
            common::raw_conn(&m.t).exec_batch("DROP TRIGGER full").unwrap();
        }
        let res = m.t.store().run_maintenance(&Settings::default(), true);
        assert_eq!(held, res.is_err(), "{res:?}");
        assert_eq!(0, m.t.store().count_purge(&PurgeScope::for_app("b.exe")).unwrap());
        assert_eq!(usize::from(held), m.set_aside().len());
        drop(hold);
        m.t.store().run_maintenance(&Settings::default(), true).unwrap();
        assert!(m.set_aside().is_empty());
        assert!(m.t.store().get(&m.first).unwrap().is_some(), "other captures keep their text");
    }
}

#[test]
fn a_purge_on_a_damaged_month_file_takes_the_file() {
    let _why = br_testwhy::why!("s22 R1: a purge that met a damaged month file deleted the rows and left the images; the next capture set the file aside and the purged images stayed until the month had no capture left. The purge sets it aside itself and deletes it");
    for held in [false, true] {
        let mut m = month();
        m.change(|d| d.fill(7));
        let lock = held.then(|| OpenOptions::new().read(true).share_mode(1 | 4).open(&m.file).unwrap());
        let one = PurgeScope { kind: "id".into(), from: None, to: None, app: None, site: None, id: Some(m.first.clone()) };
        assert_eq!(1, m.t.store().purge(&one).unwrap(), "held {held}");
        drop(lock);
        assert!(!m.file.exists() && m.set_aside().is_empty(), "held {held}");
        let id = m.add().unwrap();
        assert!(m.t.store().get_keyframe(&id).unwrap().is_some());
        assert_eq!(40, m.t.store().stats().unwrap().rows, "the other texts stay");
    }
}

#[test]
fn a_purge_leaves_a_month_file_that_is_not_proven_damaged() {
    let _why = br_testwhy::why!("s22 R1: a purge deletes a damaged month file as a whole, so it must never do that for one that is only locked, read-only, gone for now or made with another key, or that fails after it was opened: the other images of the month are still good");
    let one = |id: &str| PurgeScope { kind: "id".into(), from: None, to: None, app: None, site: None, id: Some(id.into()) };
    for how in ["locked", "read-only", "folder gone", "other key", "table page changed"] {
        let mut m = month();
        let second = m.add().unwrap();
        m.t.close();
        let dir = m.file.parent().unwrap().to_path_buf();
        let gone = dir.with_extension("gone");
        let read_only = |on: bool| {
            let mut p = fs::metadata(&m.file).unwrap().permissions();
            p.set_readonly(on);
            fs::set_permissions(&m.file, p).unwrap();
        };
        let before = fs::read(&m.file).unwrap();
        m.t.reopen();
        let mut lock = None;
        match how {
            "locked" => lock = Some(OpenOptions::new().read(true).share_mode(4).open(&m.file).unwrap()),
            "read-only" => read_only(true),
            "folder gone" => fs::rename(&dir, &gone).unwrap(),
            "other key" => {
                let other = common::TempHome::new(None);
                let s = EncryptedStore::open(other.path(), || vec![9u8; 32], None).unwrap();
                s.add_screen_capture(&screen(m.now, "a.exe", "A", true)).unwrap();
                s.close();
                fs::copy(DataPaths::keyframes_dir(other.path()).join(m.file.file_name().unwrap()), &m.file).unwrap();
            }
            _ => {
                let mut d = before.clone();
                d[2 * 4096 + 100..2 * 4096 + 2000].iter_mut().for_each(|b| *b ^= 0x55);
                fs::write(&m.file, d).unwrap();
            }
        }
        let res = m.t.store().purge(&one(&m.first));
        drop(lock);
        match how {
            "read-only" => read_only(false),
            "folder gone" => {
                let _ = fs::remove_dir_all(&dir);
                fs::rename(&gone, &dir).unwrap();
            }
            _ => {}
        }
        assert!(m.file.exists() && m.set_aside().is_empty(), "{how}: {res:?}");
        assert_eq!(how != "folder gone", res.is_err(), "{how}: {res:?}");
        if how == "other key" {
            fs::write(&m.file, &before).unwrap();
        }
        if how != "table page changed" {
            m.t.close();
            m.t.reopen();
            assert!(m.t.store().get_keyframe(&second).unwrap().is_some(), "{how}");
        }
    }
}

#[test]
fn thinning_waits_once_for_a_busy_month_file() {
    let _why = br_testwhy::why!("s22 R2: thinning waited 5 s for a busy month file on every day of the month, with the write lock held, 39 s for 6 days; a month that failed is skipped for the rest of the run and its images go with a later sweep");
    let t = TempStore::new();
    let month = Utc::now() - Duration::days(40);
    for day in 10..18 {
        let start = Utc.with_ymd_and_hms(month.year(), month.month(), day, 9, 0, 0).unwrap();
        for i in 0..6 {
            let mut c = screen(start + Duration::minutes(i), "a.exe", "A", true);
            c.change = Some(1.0);
            let id = t.store().add_screen_capture(&c).unwrap();
            t.store().settle_without_vector(&id).unwrap();
        }
    }
    let mut set = Settings::default();
    (set.retention.days, set.retention.progressive_after_days, set.retention.progressive_over_days) = (365, 1, 60);

    let file = DataPaths::keyframes_dir(t.home.path()).join(format!("{}.db", month.format("%Y-%m")));
    let c = common::raw_file(&t, &file);
    c.exec_batch("BEGIN IMMEDIATE").unwrap();
    let from = std::time::Instant::now();
    t.store().run_maintenance(&set, true).unwrap();
    let took = from.elapsed();
    c.exec_batch("ROLLBACK").unwrap();
    drop(c);
    let rows = t.store().stats().unwrap().rows;
    assert!(rows > 0 && rows <= 40, "every day was thinned: {rows}");
    assert!(took.as_secs() < 22, "{took:?}");
    set.retention.progressive_after_days = 0;
    t.store().run_maintenance(&set, true).unwrap();
    assert_eq!(rows, t.store().keyframe_count_for_test().unwrap(), "the images left are swept");
}

#[test]
fn the_rest_of_a_stopped_purge_takes_a_month_file_damaged_since_then() {
    let _why = br_testwhy::why!("s22 R1: a month file that got damaged while a purge waited kept the purged images: the rest of the purge deleted only the rows, and the next capture set the file aside; every slice sets a damaged file aside itself before its rows go");
    let mut m = month();
    for i in 0..1100 {
        m.t.store().add_screen_capture(&screen(m.now + Duration::milliseconds(100 + i), "b.exe", "B", true)).unwrap();
    }
    let stop = "CREATE TRIGGER stop BEFORE DELETE ON captures WHEN old.app = 'b.exe' BEGIN SELECT RAISE(ABORT, 'stop'); END";
    common::raw_conn(&m.t).exec_batch(stop).unwrap();
    assert!(matches!(m.t.store().purge(&PurgeScope::for_app("b.exe")), Err(br_core::StoreError::PurgePending)));
    common::raw_conn(&m.t).exec_batch("DROP TRIGGER stop").unwrap();
    m.change(|d| d[100..2000].iter_mut().for_each(|b| *b ^= 0x55));
    m.t.store().run_maintenance(&Settings::default(), true).unwrap();
    m.add().unwrap();
    assert!(m.set_aside().is_empty());
    assert_eq!(40, m.t.store().count_purge(&PurgeScope::for_app("a.exe")).unwrap(), "other captures keep their text");
}

#[test]
fn a_purge_keeps_a_good_month_file_with_the_log_of_another_file() {
    let _why = br_testwhy::why!("s22 review F1: a good month file with the -wal of another file next to it, as after copying it back from a backup, reads as \"not a database\"; it counted as damaged and a purge of one capture deleted the images of the whole month");
    let mut m = month();
    let second = m.add().unwrap();
    m.t.close();
    let good = fs::read(&m.file).unwrap();
    let wal = PathBuf::from(format!("{}-wal", m.file.display()));
    let other = common::TempHome::new(None);
    let s = EncryptedStore::open(other.path(), || vec![9u8; 32], None).unwrap();
    s.add_screen_capture(&screen(m.now, "a.exe", "A", true)).unwrap();
    let foreign = DataPaths::keyframes_dir(other.path()).join(wal.file_name().unwrap());
    fs::copy(&foreign, &wal).unwrap();
    let foreign_log = fs::read(&foreign).unwrap();
    s.close();
    assert!(fs::metadata(&wal).unwrap().len() > 4096);
    m.t.reopen();
    let one = PurgeScope { kind: "id".into(), from: None, to: None, app: None, site: None, id: Some(m.first.clone()) };
    let res = m.t.store().purge(&one);
    assert_eq!(1, res.unwrap(), "the log of the other file is moved away, so the image can be deleted");
    assert!(m.set_aside().is_empty());
    assert!(m.t.store().get_keyframe(&second).unwrap().is_some(), "the other images are still there");
    assert_eq!(40, m.t.store().keyframe_count_for_test().unwrap());

    m.t.close();
    fs::write(&m.file, &good).unwrap();
    fs::write(&wal, foreign_log).unwrap();
    m.t.reopen();
    m.add().unwrap();
    assert!(m.set_aside().is_empty(), "a capture does not put the good file away either");
    assert_eq!(42, m.t.store().keyframe_count_for_test().unwrap());
}

#[test]
fn a_damaged_older_month_does_not_keep_its_captures_waiting() {
    let _why = br_testwhy::why!("C4 rest: the captures of a damaged month that is over waited forever for their search data, because only a new capture put the file away; the maintenance does it too");
    let mut t = TempStore::new();
    let old = Utc::now() - Duration::days(40);
    for i in 0..40 {
        let mut c = screen(old + Duration::milliseconds(i), "a.exe", "A", true);
        c.image = vec![i as u8 + 1; 3000];
        t.store().add_screen_capture(&c).unwrap();
    }
    t.close();
    let file = DataPaths::keyframes_dir(t.home.path()).join(format!("{}.db", old.format("%Y-%m")));
    let len = fs::metadata(&file).unwrap().len();
    fs::write(&file, vec![7u8; len as usize]).unwrap();
    t.reopen();
    assert!(t.store().take_pending_embeddings(100).unwrap().is_empty());
    assert_eq!(40, t.store().pending_embedding_count().unwrap());
    t.store().run_maintenance(&Settings::default(), true).unwrap();
    assert!(t.store().take_pending_embeddings(100).unwrap().is_empty());
    assert_eq!(0, t.store().pending_embedding_count().unwrap());
    assert!(!file.exists());
}
