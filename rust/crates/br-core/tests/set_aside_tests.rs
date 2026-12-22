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
use chrono::{DateTime, Duration, Utc};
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
fn a_month_file_that_is_not_proven_damaged_stays() {
    let _why = br_testwhy::why!("sweep21 C4: a month file that is locked, belongs to another key or cannot be judged must not be moved, its images may still be fine");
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
    m.change(|d| *d = foreign);
    assert!(m.add().is_err());
    assert!(m.t.store().get_storage_use().unwrap().file_bytes > 0, "one unreadable month does not hide the rest");
    m.change(|d| {
        let mut x = 1u32;
        d.iter_mut().for_each(|b| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *b = (x >> 24) as u8;
        });
    });
    assert!(m.add().is_err());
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
    assert!(m.t.store().purge(&id_scope(&m.first)).is_err(), "the image is left");
    m.add().unwrap();
    assert_eq!(1, m.set_aside().len());
    let later = Utc::now() + Duration::seconds(1);
    m.t.store().delete_images_left_in(m.now, later).unwrap();
    assert_eq!(1, m.set_aside().len(), "a purge made after it was set aside looks at its captures itself");
    m.t.store().delete_images_left_in(m.now, m.now).unwrap();
    assert!(m.set_aside().is_empty(), "the retry of that purge takes the file");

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
    let _why = br_testwhy::why!("r-s21c R2: a damaged file stayed until the hourly maintenance, so a storage check deleted its captures, gained nothing and went on with newer history; the file goes with the last capture of its month");
    let mut m = month();
    m.change(|d| d.fill(7));
    m.add().unwrap();
    assert_eq!(40, m.t.store().delete_for_space(40).unwrap());
    assert_eq!(1, m.set_aside().len(), "one capture of the month is left");
    assert_eq!(1, m.t.store().delete_for_space(40).unwrap());
    assert!(m.set_aside().is_empty());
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
        m.change(|d| d[100..2000].iter_mut().for_each(|b| *b ^= 0x55));
        m.t.store().add_screen_capture(&screen(Utc::now(), "c.exe", "C", true)).unwrap();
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
