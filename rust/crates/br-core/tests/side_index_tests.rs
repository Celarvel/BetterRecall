// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Side table of the vectors, bulk deletes, the clean-stop mark and the store counters.

mod common;

use br_contracts::{CaptureKind, DataPaths, NewReplayFrame, PurgeScope, SearchMode, SearchRequest, Settings};
use br_core::store::StoreError;
use br_core::{Connection, EncryptedStore};
use chrono::{DateTime, Duration as ChronoDuration, Utc};

use common::{FAKE_WEBP, TempStore, add_ready, audio, find, hex_upper, insert_synthetic, raw_conn, screen, vec_info, vec_seeded, vec_seeded_dim};

const TOKEN: &str = "zebrafinch";

fn count(t: &TempStore, sql: &str) -> i64 {
    raw_conn(t).query_scalar_i64(sql, &[]).expect("count").unwrap_or(-1)
}

fn assert_side_table_matches(t: &TempStore, vectors: i64, at: &str) {
    assert_eq!(vectors, count(t, "SELECT count(*) FROM vectors"), "vectors after {at}");
    assert_eq!(vectors, count(t, "SELECT count(*) FROM vecidx"), "side rows after {at}");
    assert_eq!(
        vectors,
        count(
            t,
            "SELECT count(*) FROM vecidx x JOIN vectors v ON v.rid = x.rid AND v.bin = x.bin AND v.dim = x.dim
             JOIN vecspaces s ON s.id = x.space AND s.model_id = v.model_id AND s.revision = v.revision
             JOIN captures c ON c.rid = x.rid AND c.ts = x.ts AND c.kind = x.kind AND c.app_lc = x.app_lc AND c.site = x.site"
        ),
        "equal rows after {at}"
    );
    let s = t.store().stats().expect("stats");
    assert_eq!(vectors, s.vectors, "vector counter after {at}");
    assert_eq!(count(t, "SELECT count(*) FROM captures WHERE state = 1"), s.rows, "row counter after {at}");
}

fn synthetic(s: &EncryptedStore, n: i32, from: DateTime<Utc>, title: &str) {
    insert_synthetic(
        s,
        (0..n).map(|i| {
            (from + ChronoDuration::seconds(i64::from(i)), "bulk.exe".to_string(), format!("{title} {i}"), vec_seeded(i))
        }),
        &vec_info(),
    );
}

fn token_in_text_index(t: &TempStore) -> bool {
    count(t, &format!("SELECT count(*) FROM fts_data WHERE instr(block, CAST('{TOKEN}' AS BLOB)) > 0")) > 0
}

fn keyframes(t: &TempStore, month: &str) -> i64 {
    let c = Connection::open(&t.home.path().join("keyframes").join(format!("{month}.db"))).expect("kf");
    c.exec_batch("PRAGMA cipher='sqlcipher'; PRAGMA legacy=4;").expect("cipher");
    c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key))).expect("key");
    c.query_scalar_i64("SELECT count(*) FROM kf", &[]).expect("count").unwrap_or(-1)
}

fn range(from: DateTime<Utc>, to: DateTime<Utc>) -> PurgeScope {
    PurgeScope { kind: "range".into(), from: Some(from), to: Some(to), app: None, site: None, id: None }
}

#[test]
fn every_vector_delete_removes_the_side_row_l2() {
    let _why = br_testwhy::why!("0.8.0 L2: sign bits, app and site names are kept a second time in vecidx; triggers remove that row in the transaction that deletes the vector, so no purge leaves them behind");
    let t = TempStore::new();
    let s = t.store();
    let now = Utc::now();
    let day = ChronoDuration::days(1);
    let one = add_ready(s, now - day, "One", &vec_seeded(1), "a.exe", true);
    add_ready(s, now - day, "Two", &vec_seeded(2), "b.exe", true);
    let three = add_ready(s, now - day, "Three", &vec_seeded(3), "c.exe", true);
    add_ready(s, now - day * 60, "Expired", &vec_seeded(4), "c.exe", true);
    add_ready(s, now - day * 3, "Range", &vec_seeded(5), "c.exe", true);
    let mut sited = screen(now - day, "c.exe", "Site", true);
    sited.site = "www.Example.com".to_string();
    let sited = s.add_screen_capture(&sited).expect("site");
    s.set_embedding(&sited, &vec_seeded(6), &vec_info()).expect("embed");
    let frame = s
        .add_replay_frame(&NewReplayFrame {
            ts: now - ChronoDuration::minutes(5),
            app: "c.exe".into(),
            title: "Replay".into(),
            monitor: 0,
            width: 10,
            height: 10,
            image: FAKE_WEBP.to_vec(),
            image_mime: "image/webp".into(),
            site: String::new(),
            replay_id: "rp".into(),
            offset_ms: 0,
            captured_at: None,
        })
        .expect("replay");
    s.set_embedding(&frame, &vec_seeded(7), &vec_info()).expect("embed");
    add_ready(s, now - day, "Kept", &vec_seeded(8), "c.exe", true);
    assert_side_table_matches(&t, 8, "insert");

    s.set_embedding(&three, &vec_seeded(9), &vec_info()).expect("again");
    assert_side_table_matches(&t, 8, "a new vector for the same row");
    s.purge(&PurgeScope::for_id(&one)).expect("id");
    assert_side_table_matches(&t, 7, "purge id");
    s.purge(&PurgeScope::for_app("b")).expect("app");
    assert_side_table_matches(&t, 6, "purge app");
    s.purge(&PurgeScope::for_site("example.com")).expect("site");
    assert_side_table_matches(&t, 5, "purge site");
    s.purge(&range(now - day * 4, now - day * 2)).expect("range");
    assert_side_table_matches(&t, 4, "purge range");
    s.delete_replay_frames("rp").expect("replay");
    assert_side_table_matches(&t, 3, "replay delete");
    s.drop_capture(&three, "test").expect("drop");
    assert_side_table_matches(&t, 2, "drop");
    let mut set = Settings::default();
    set.retention.days = 30;
    s.run_maintenance(&set, true).expect("maintenance");
    assert_side_table_matches(&t, 1, "retention");
    s.delete_for_space(1).expect("space");
    assert_side_table_matches(&t, 0, "delete for space");
}

#[test]
fn an_old_store_gets_the_side_table_once_and_older_writes_stay_in_step_l2() {
    let _why = br_testwhy::why!("0.8.0 L2: a store from 0.7.1 has no side table, so the first open fills it; 0.7.1 can still open the file later and its inserts and deletes reach the table through triggers in the file");
    let mut t = TempStore::new();
    let now = Utc::now();
    let a = add_ready(t.store(), now - ChronoDuration::hours(2), "Alpha", &vec_seeded(1), "a.exe", true);
    let b = add_ready(t.store(), now - ChronoDuration::hours(1), "Beta", &vec_seeded(2), "b.exe", true);
    t.close();
    raw_conn(&t)
        .exec_batch(
            "DROP TRIGGER vectors_side_added; DROP TRIGGER vectors_side_changed; DROP TRIGGER vectors_side_deleted;
             DROP TRIGGER captures_kf_added; DROP TRIGGER captures_kf_deleted;
             DROP TRIGGER captures_purge_left; DROP TABLE purge_left;
             DROP TABLE vecidx; DROP TABLE vecspaces; DROP INDEX ix_captures_ocr; DROP INDEX ix_captures_facets; DROP INDEX ix_captures_fg_app;
             DELETE FROM meta WHERE k IN ('vecidx', 'kf_clean', 'thin_done');",
        )
        .expect("0.7.1 store");
    t.reopen();
    assert_side_table_matches(&t, 2, "migration");
    let first = |t: &TempStore, seed| find(t.store(), "", &vec_seeded(seed), SearchMode::Vector, 1, 1 << 20).results[0].id.clone();
    assert_eq!((a.clone(), b), (first(&t, 1), first(&t, 2)));

    t.close();
    raw_conn(&t)
        .exec_batch(
            "INSERT INTO captures(id, ts, kind, app, app_lc, exe, title, text, monitor, width, height, dhash, duration_ms, state, has_keyframe, keep_keyframe, kf_month, site)
             SELECT 's_old', ts + 1, 0, app, app_lc, exe, 'Old', NULL, 0, 1, 1, 0, 0, 1, 0, 0, NULL, '' FROM captures WHERE title = 'Beta';
             INSERT INTO vectors(rid, model_id, revision, dim, vec, bin)
             SELECT (SELECT rid FROM captures WHERE id = 's_old'), model_id, 'r0', dim, vec, bin FROM vectors LIMIT 1;
             DELETE FROM vectors WHERE rid = (SELECT rid FROM captures WHERE title = 'Beta');
             DELETE FROM captures WHERE title = 'Beta';",
        )
        .expect("0.7.1 writes");
    t.reopen();
    assert_side_table_matches(&t, 2, "writes of an older version");
    assert_eq!(a, first(&t, 1), "the row of another model revision is not searched");
}

#[test]
fn lowering_the_vector_size_works_in_batches_f22() {
    let _why = br_testwhy::why!("0.8.0 F22: a smaller index.dim read every vector into memory under the write lock; it now shortens 500 rows at a time and also finishes a run that was stopped in the middle");
    let mut t = TempStore::new();
    synthetic(t.store(), 1203, Utc::now() - ChronoDuration::hours(2), "Row");
    t.close();
    raw_conn(&t)
        .exec_batch("UPDATE vectors SET dim = 256, vec = substr(vec, 1, 1024), bin = substr(bin, 1, 32) WHERE rid <= 500")
        .expect("stopped run");
    t.reopen();
    let mut small = vec_info();
    small.dim = 256;
    t.store().ensure_embedding_space(&small).expect("space");
    assert_side_table_matches(&t, 1203, "truncation");
    assert_eq!(0, count(&t, "SELECT count(*) FROM vectors WHERE dim <> 256 OR length(vec) <> 1024 OR length(bin) <> 32"));
    let q = vec_seeded_dim(1200, 768);
    let top = find(t.store(), "", &q[..256], SearchMode::Vector, 1, 1 << 20);
    assert_eq!("Row 1200", top.results[0].title);
}

#[test]
fn a_bulk_purge_leaves_no_words_and_keeps_new_rows_l11() {
    let _why = br_testwhy::why!("0.8.0 L11: more than 1000 rows are deleted with FTS5 secure-delete off and the write lock given back between slices; the purge may only return after optimize removed the words, and it must not take rows that reuse a deleted row number");
    let t = TempStore::new();
    let s = t.store();
    let now = Utc::now();
    let from = now - ChronoDuration::hours(5);
    synthetic(s, 3000, from, TOKEN);
    assert!(token_in_text_index(&t));
    let stop = std::sync::atomic::AtomicBool::new(false);
    let added = std::thread::scope(|sc| {
        let h = sc.spawn(|| {
            let mut ids = Vec::new();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let id = s.add_screen_capture(&screen(Utc::now(), "new.exe", "Fresh", true)).expect("add");
                s.set_embedding(&id, &vec_seeded(1), &vec_info()).expect("embed");
                ids.push(id);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            ids
        });
        assert_eq!(3000, s.purge(&range(from, now - ChronoDuration::hours(1))).expect("purge"));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        h.join().expect("writer")
    });
    assert!(!token_in_text_index(&t));
    assert_eq!(1, count(&t, "SELECT count(*) FROM meta WHERE k = 'fts_secure_delete'"));
    assert_eq!(1, count(&t, "SELECT v FROM fts_config WHERE k = 'secure-delete'"));
    assert_side_table_matches(&t, added.len() as i64, "bulk purge");
}

#[test]
fn bulk_retention_leaves_no_words_l11() {
    let _why = br_testwhy::why!("0.8.0 L11: retention of more than 1000 rows also switches FTS5 secure-delete off; the same maintenance run must optimize the text index and switch it on again");
    let t = TempStore::new();
    synthetic(t.store(), 1100, Utc::now() - ChronoDuration::days(40), TOKEN);
    assert!(token_in_text_index(&t));
    let mut set = Settings::default();
    set.retention.days = 30;
    t.store().run_maintenance(&set, true).expect("maintenance");
    assert!(!token_in_text_index(&t));
    assert_eq!(1, count(&t, "SELECT v FROM fts_config WHERE k = 'secure-delete'"));
    assert_side_table_matches(&t, 0, "bulk retention");
}

#[test]
fn orphan_keyframes_are_looked_for_only_after_an_unclean_stop_l5() {
    let _why = br_testwhy::why!("0.8.0 L5: every start read all keyframe files; a mark in meta that exists only between a clean close and the next open now skips that, and after a crash the orphans still go");
    let mut t = TempStore::new();
    let set = Settings::default();
    let mark = |t: &TempStore| count(t, "SELECT count(*) FROM meta WHERE k = 'kf_clean'");
    let now = Utc::now();
    let id = add_ready(t.store(), now - ChronoDuration::hours(1), "Lost", &vec_seeded(1), "a.exe", true);
    add_ready(t.store(), now - ChronoDuration::hours(1), "Kept", &vec_seeded(2), "a.exe", true);
    assert_eq!(2, t.store().stats().expect("stats").vectors);
    t.close();
    assert_eq!(0, mark(&t), "closed before the first sweep");
    t.reopen();
    t.store().run_maintenance(&set, false).expect("sweep");
    t.close();
    assert_eq!(1, mark(&t));
    t.reopen();
    assert_eq!(0, mark(&t), "an open store is not marked");
    t.close();
    assert_eq!(1, mark(&t), "no sweep needed, still clean");
    raw_conn(&t)
        .exec_batch(&format!("DELETE FROM vectors WHERE rid = (SELECT rid FROM captures WHERE id = '{id}'); DELETE FROM captures WHERE id = '{id}'"))
        .expect("crash between the two files");
    assert_eq!(0, mark(&t));
    let month = DateTime::format(&(now - ChronoDuration::hours(1)), "%Y-%m").to_string();
    assert_eq!(2, keyframes(&t, &month));
    t.reopen();
    t.store().run_maintenance(&set, false).expect("sweep");
    assert_eq!(1, keyframes(&t, &month));
}

#[test]
fn a_filtered_text_search_finds_rows_with_and_without_a_vector_l13() {
    let _why = br_testwhy::why!("0.8.0 L13: the filter of a text search is answered from the RAM index; rows without a vector are not in it and still go through SQL");
    let t = TempStore::new();
    let s = t.store();
    let now = Utc::now();
    let mut want = Vec::new();
    for (i, app) in ["Mail.exe", "notes.exe", "Mail.exe", "notes.exe"].into_iter().enumerate() {
        let mut c = screen(now - ChronoDuration::minutes(i as i64 + 1), app, "Report", true);
        c.site = if i < 2 { "www.Example.com".into() } else { "other.org".into() };
        let id = s.add_screen_capture(&c).expect("add");
        if i % 4 < 2 {
            s.set_embedding(&id, &vec_seeded(i as i32), &vec_info()).expect("embed");
        } else {
            s.settle_without_vector(&id).expect("settle");
        }
        want.push(id);
    }
    let heard = s.add_audio_capture(&audio(now - ChronoDuration::minutes(9), "Report", "mail.exe")).expect("audio");
    s.set_embedding(&heard, &vec_seeded(9), &vec_info()).expect("embed");
    let ask = |app: Option<&str>, site: Option<&str>, kind: Option<CaptureKind>, from: Option<DateTime<Utc>>| {
        let mut ids: Vec<String> = s
            .search(
                &SearchRequest {
                    q: "report".into(),
                    limit: Some(20),
                    offset: None,
                    from,
                    to: None,
                    app: app.map(String::from),
                    kind: kind.map(|k| vec![k]),
                    mode: SearchMode::Text,
                    site: site.map(String::from),
                },
                &[],
                20,
                1 << 20,
            )
            .expect("search")
            .results
            .into_iter()
            .map(|h| h.id)
            .collect();
        ids.sort();
        ids
    };
    let ids = |list: &[&String]| {
        let mut v: Vec<String> = list.iter().map(|s| (*s).clone()).collect();
        v.sort();
        v
    };
    assert_eq!(ids(&[&want[0], &want[2]]), ask(Some("MAIL.exe"), None, Some(CaptureKind::Screen), None));
    assert_eq!(ids(&[&want[0], &want[2], &heard]), ask(Some("mail.exe"), None, None, None));
    assert_eq!(ids(&[&want[0], &want[1]]), ask(None, Some("example.com"), None, None));
    assert_eq!(ids(&[&want[2], &want[3]]), ask(None, Some("other.org"), None, None));
    assert_eq!(ids(&[&want[0]]), ask(None, None, None, Some(now - ChronoDuration::seconds(90))));
}

#[test]
fn the_backlog_query_starts_at_the_queue_b2() {
    let _why = br_testwhy::why!("0.8.0 B2: with a short queue the backlog query read all captures under the write lock; it now walks jobs and looks up each capture by row number");
    let t = TempStore::new();
    let plan = t.store().take_backlog_query_plan_for_test().expect("plan");
    assert!(plan.contains("SCAN j") && plan.contains("SEARCH c USING INTEGER PRIMARY KEY"), "plan: {plan}");
    assert!(!plan.contains("TEMP B-TREE"), "plan: {plan}");
}

#[test]
fn a_failed_maintenance_step_still_removes_the_words_s1() {
    let _why = br_testwhy::why!("0.8.0 review S1: bulk retention switched secure-delete off and an unreadable keyframe file stopped the run before optimize, so words of expired rows stayed; optimize now follows the deletes and also runs after a failed step");
    let t = TempStore::new();
    synthetic(t.store(), 1100, Utc::now() - ChronoDuration::days(40), TOKEN);
    let dir = t.home.path().join("keyframes");
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(dir.join("2099-01.db"), vec![7u8; 8192]).expect("unreadable file");
    let mut set = Settings::default();
    set.retention.days = 30;
    assert!(t.store().run_maintenance(&set, true).is_err());
    assert_eq!(0, t.store().stats().expect("stats").rows);
    assert!(!token_in_text_index(&t));
    assert_eq!(1, count(&t, "SELECT v FROM fts_config WHERE k = 'secure-delete'"));
}

#[test]
fn small_deletes_remove_their_words_while_secure_delete_is_off_s1() {
    let _why = br_testwhy::why!("0.8.0 review S1: while a stopped bulk delete left secure-delete off, drop_capture and delete_for_space returned Ok but the deleted words stayed in the text index");
    let mut t = TempStore::new();
    for space in [false, true] {
        let id = add_ready(t.store(), Utc::now(), TOKEN, &vec_seeded(1), "a.exe", true);
        raw_conn(&t)
            .exec_batch("DELETE FROM meta WHERE k = 'fts_secure_delete'; INSERT INTO fts(fts, rank) VALUES('secure-delete', 0)")
            .expect("stopped bulk delete");
        assert!(token_in_text_index(&t));
        if space {
            assert_eq!(1, t.store().delete_for_space(1).expect("space"));
        } else {
            t.store().drop_capture(&id, "test").expect("drop");
        }
        assert!(!token_in_text_index(&t), "space: {space}");
    }
    t.close();
}

#[test]
fn an_updated_store_opens_when_nothing_can_be_written_s2() {
    let _why = br_testwhy::why!("0.8.0 review S2: on a full disk the open failed when the clean-stop mark could not be removed or the text index not optimized, so nothing could be deleted; both are now logged and tried again later");
    let mut t = TempStore::new();
    add_ready(t.store(), Utc::now(), "Kept", &vec_seeded(1), "a.exe", true);
    t.store().run_maintenance(&Settings::default(), false).expect("sweep");
    t.close();
    assert_eq!(1, count(&t, "SELECT count(*) FROM meta WHERE k = 'kf_clean'"));
    raw_conn(&t)
        .exec_batch(
            "DELETE FROM meta WHERE k = 'fts_secure_delete';
             CREATE TRIGGER full_a BEFORE DELETE ON meta WHEN old.k = 'kf_clean' BEGIN SELECT RAISE(ABORT, 'disk full'); END;
             CREATE TRIGGER full_b BEFORE INSERT ON meta WHEN new.k = 'fts_secure_delete' BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .expect("full disk");
    t.reopen();
    assert_eq!(1, t.store().stats().expect("stats").rows);
}

#[test]
fn a_migration_without_space_says_so_s2() {
    let _why = br_testwhy::why!("0.8.0 review S2: the one-time fill of the side table on a full disk ended in a bare SQLite error; the free space is checked first and the error says how much to free up");
    let mb = 1024 * 1024;
    let e = EncryptedStore::check_migration_space(Some(5 * mb), 20 * mb).expect_err("no space");
    assert!(matches!(e, StoreError::NoSpace(20)));
    assert!(e.to_string().contains("Free up at least 20 MB"), "{e}");
    assert!(EncryptedStore::check_migration_space(Some(20 * mb), 20 * mb).is_ok());
    assert!(EncryptedStore::check_migration_space(None, 20 * mb).is_ok());
}

#[test]
fn a_missing_side_row_comes_back_s3() {
    let _why = br_testwhy::why!("0.8.0 review S3: a vector without its side row never got one again, because a new vector only updated the side row; it is now written anew, and an open repairs rows that differ");
    let mut t = TempStore::new();
    let id = add_ready(t.store(), Utc::now(), "One", &vec_seeded(1), "a.exe", true);
    add_ready(t.store(), Utc::now(), "Two", &vec_seeded(2), "b.exe", true);
    raw_conn(&t).exec_batch("DELETE FROM vecidx").expect("lost");
    t.store().set_embedding(&id, &vec_seeded(3), &vec_info()).expect("again");
    assert_eq!(1, count(&t, "SELECT count(*) FROM vecidx"));
    t.reopen();
    assert_side_table_matches(&t, 2, "repair of a missing row");
    raw_conn(&t)
        .exec_batch("INSERT INTO vecidx SELECT 999, space, dim, ts, kind, app_lc, site, bin FROM vecidx LIMIT 1")
        .expect("extra");
    t.reopen();
    assert_side_table_matches(&t, 2, "repair of an extra row");
}

#[test]
fn a_stopped_shortening_is_undone_when_the_old_size_returns_s4() {
    let _why = br_testwhy::why!("0.8.0 review S4: shortening stopped after some batches and then the old index.dim came back, so the short rows were never embedded again; the target size is saved before the first batch and those rows are queued");
    let t = TempStore::new();
    let s = t.store();
    for i in 0..3 {
        add_ready(s, Utc::now() - ChronoDuration::minutes(i), "Screen", &vec_seeded(i as i32), "a.exe", true);
    }
    synthetic(s, 700, Utc::now() - ChronoDuration::hours(2), "Row");
    raw_conn(&t)
        .exec_batch("CREATE TRIGGER stop BEFORE UPDATE ON vectors WHEN old.rid = 600 BEGIN SELECT RAISE(ABORT, 'stop'); END")
        .expect("trigger");
    let mut small = vec_info();
    small.dim = 256;
    assert!(s.ensure_embedding_space(&small).is_err());
    raw_conn(&t).exec_batch("DROP TRIGGER stop").expect("drop");
    assert_eq!(500, count(&t, "SELECT count(*) FROM vectors WHERE dim = 256"));
    assert_eq!(0, count(&t, "SELECT count(*) FROM jobs"));
    s.ensure_embedding_space(&vec_info()).expect("old size");
    assert_eq!(3, count(&t, "SELECT count(*) FROM jobs"));
    assert_eq!(0, count(&t, "SELECT count(*) FROM meta WHERE k = 'shorten_to'"));
}

#[test]
fn delete_all_waits_for_a_running_purge_s6() {
    let _why = br_testwhy::why!("0.8.0 review S6: Delete all closed the store between two slices of a bulk purge, and that purge reported 'Store is disposed.'; the close now waits for the purge");
    let t = TempStore::new();
    let s = t.store();
    let from = Utc::now() - ChronoDuration::hours(5);
    synthetic(s, 3000, from, "Row");
    std::thread::scope(|sc| {
        let h = sc.spawn(|| s.purge(&range(from, from + ChronoDuration::hours(2))));
        while s.stats().expect("stats").rows == 3000 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        s.close_for_purge_all();
        assert_eq!(3000, h.join().expect("purge thread").expect("purge"));
    });
}

#[test]
fn a_stopped_purge_is_finished_at_the_next_open_s7() {
    let _why = br_testwhy::why!("0.8.0 review S7: rows a purge had not reached when it stopped stayed for good; their row numbers are saved before the first slice and deleted at the next open");
    let mut t = TempStore::new();
    let from = Utc::now() - ChronoDuration::hours(5);
    synthetic(t.store(), 1500, from, TOKEN);
    add_ready(t.store(), Utc::now(), "Kept", &vec_seeded(1), "a.exe", true);
    raw_conn(&t)
        .exec_batch("CREATE TRIGGER stop BEFORE DELETE ON captures WHEN old.rid = 700 BEGIN SELECT RAISE(ABORT, 'stop'); END")
        .expect("trigger");
    assert!(t.store().purge(&range(from, from + ChronoDuration::hours(2))).is_err());
    raw_conn(&t).exec_batch("DROP TRIGGER stop").expect("drop");
    assert_eq!(1001, t.store().stats().expect("stats").rows);
    add_ready(t.store(), Utc::now(), "New", &vec_seeded(2), "a.exe", true);
    t.reopen();
    assert_side_table_matches(&t, 2, "finished purge");
    assert!(!token_in_text_index(&t));
    assert_eq!(0, count(&t, "SELECT count(*) FROM purge_left"));
}

#[test]
fn a_restored_store_file_is_swept_l5() {
    let _why = br_testwhy::why!("0.8.0 review of L5: an older store.db with the clean mark, put back next to newer keyframe files, skipped the orphan sweep; the mark names the newest keyframe file with its size and time");
    let mut t = TempStore::new();
    let set = Settings::default();
    let now = Utc::now();
    let month = now.format("%Y-%m").to_string();
    add_ready(t.store(), now, "First", &vec_seeded(1), "a.exe", true);
    t.store().run_maintenance(&set, false).expect("sweep");
    t.close();
    let db = DataPaths::store_db(t.home.path());
    let copy = t.home.path().join("copy.db");
    std::fs::copy(&db, &copy).expect("copy");
    t.reopen();
    add_ready(t.store(), now, "Second", &vec_seeded(2), "a.exe", true);
    t.close();
    std::fs::copy(&copy, &db).expect("restore");
    assert_eq!(2, keyframes(&t, &month));
    t.reopen();
    t.store().run_maintenance(&set, false).expect("sweep");
    assert_eq!(1, keyframes(&t, &month));
}

fn stop_at(t: &TempStore, title: &str) {
    raw_conn(t)
        .exec_batch(&format!(
            "CREATE TRIGGER stop BEFORE DELETE ON captures WHEN old.title = '{title}' BEGIN SELECT RAISE(ABORT, 'stop'); END"
        ))
        .expect("trigger");
}

#[test]
fn rows_left_by_one_purge_do_not_touch_the_next_r1() {
    let _why = br_testwhy::why!("0.8.0 review R1: rows left by a failed purge were deleted first by the next purge, which then failed at the same row with nothing deleted, or reported more rows than its preview; each purge now works through its own rows only");
    let t = TempStore::new();
    let s = t.store();
    let a = Utc::now() - ChronoDuration::hours(9);
    let b = Utc::now() - ChronoDuration::hours(5);
    synthetic(s, 1500, a, "A");
    synthetic(s, 1200, b, "B");
    stop_at(&t, "A 700");
    let first = s.purge(&range(a, a + ChronoDuration::hours(2)));
    assert!(matches!(first, Err(StoreError::PurgePending)), "{first:?}");
    assert_eq!(1000, count(&t, "SELECT count(*) FROM purge_left"));
    assert_eq!(1200, s.purge(&range(b, b + ChronoDuration::hours(2))).expect("second"));
    assert_eq!(1000, count(&t, "SELECT count(*) FROM purge_left"));
    assert_side_table_matches(&t, 1000, "second purge");
}

#[test]
fn a_purge_in_slices_removes_the_saved_rule_variables_d1() {
    let _why = br_testwhy::why!("D-1 in 0.8.0: a big delete runs in slices on its own path; it removes the Recall Gate variables too, also when it stops early");
    let t = TempStore::new();
    let s = t.store();
    let from = Utc::now() - ChronoDuration::hours(9);
    synthetic(s, 1500, from, "A");
    s.set_meta(br_core::GATE_VARS_META_KEY, Some("{\"last\":\"A 1\"}")).expect("meta");
    stop_at(&t, "A 700");
    assert!(matches!(s.purge(&range(from, from + ChronoDuration::hours(2))), Err(StoreError::PurgePending)));
    assert_eq!(None, s.get_meta(br_core::GATE_VARS_META_KEY).expect("meta"));
}

#[test]
fn maintenance_finishes_a_stopped_purge_r2() {
    let _why = br_testwhy::why!("0.8.0 review R2: rows of a failed purge waited for the next start; maintenance now deletes them, and one row that still fails does not hold up the others");
    let t = TempStore::new();
    let s = t.store();
    let from = Utc::now() - ChronoDuration::hours(9);
    synthetic(s, 1500, from, TOKEN);
    stop_at(&t, &format!("{TOKEN} 100"));
    assert!(s.purge(&range(from, from + ChronoDuration::hours(2))).is_err());
    assert_eq!(1500, s.stats().expect("stats").rows);
    let set = Settings::default();
    s.run_maintenance(&set, false).expect("maintenance");
    assert_eq!(500, s.stats().expect("stats").rows);
    raw_conn(&t).exec_batch("DROP TRIGGER stop").expect("drop");
    s.run_maintenance(&set, false).expect("maintenance");
    assert_side_table_matches(&t, 0, "maintenance");
    assert!(!token_in_text_index(&t));
}

#[test]
fn a_purge_that_cannot_delete_its_traces_still_deletes_its_rows_at_once_r2() {
    let _why = br_testwhy::why!("0.8.0 review R2: when the traces of a purge could not be deleted its rows stayed visible and were deleted later without a word; since sweep 21 a failed step does not stop the next one, so the rows go at once, nothing is left for later and the error is reported");
    let t = TempStore::new();
    let s = t.store();
    let from = Utc::now() - ChronoDuration::hours(9);
    synthetic(s, 1100, from, "Row");
    s.add_history("query", from + ChronoDuration::minutes(1), 10).expect("history");
    raw_conn(&t)
        .exec_batch("CREATE TRIGGER stop BEFORE DELETE ON search_history BEGIN SELECT RAISE(ABORT, 'stop'); END")
        .expect("trigger");
    let res = s.purge(&range(from, from + ChronoDuration::hours(2)));
    assert!(matches!(res, Err(StoreError::Sqlite(_))), "{res:?}");
    assert_eq!(0, count(&t, "SELECT count(*) FROM purge_left"));
    assert_eq!(0, s.stats().expect("stats").rows);
}

#[test]
fn a_vector_without_a_capture_is_repaired_once_r4() {
    let _why = br_testwhy::why!("0.8.0 review R4: a vector without a capture never gets a side row, so the row counts differed for good and every open repaired again; the repair deletes such vectors");
    let mut t = TempStore::new();
    add_ready(t.store(), Utc::now(), "Kept", &vec_seeded(1), "a.exe", true);
    raw_conn(&t)
        .exec_batch("INSERT INTO vectors SELECT 999, model_id, revision, dim, vec, bin FROM vectors LIMIT 1")
        .expect("lone vector");
    t.reopen();
    assert_side_table_matches(&t, 1, "repair");
}

#[test]
fn a_store_of_the_first_side_table_version_opens_r5() {
    let _why = br_testwhy::why!("0.8.0 review R5: a development store with the first version of the side table has no purge_left table and did not open; the version in meta changed, so the tables are made again");
    let mut t = TempStore::new();
    add_ready(t.store(), Utc::now(), "Kept", &vec_seeded(1), "a.exe", true);
    t.close();
    raw_conn(&t)
        .exec_batch("DROP TRIGGER captures_purge_left; DROP TABLE purge_left; UPDATE meta SET v = '1' WHERE k = 'vecidx'")
        .expect("first version");
    t.reopen();
    assert_side_table_matches(&t, 1, "new version");
}

#[test]
fn thinning_that_failed_is_tried_again_at_the_next_run_s22_m1() {
    let _why = br_testwhy::why!("s22 M1: since the merge of sweep 21 a day that could not be thinned no longer ends the maintenance run, but the run was still written down as done, so nothing was thinned for 24 hours; the mark is written only when no day failed");
    let t = TempStore::new();
    let day = Utc::now() - ChronoDuration::days(20);
    insert_synthetic(
        t.store(),
        (0..200).map(|i| (day + ChronoDuration::seconds(i64::from(i)), "a.exe".to_string(), "Same".to_string(), vec_seeded(i))),
        &vec_info(),
    );
    let mut set = Settings::default();
    set.retention.days = 365;
    set.retention.progressive_after_days = 5;
    set.retention.progressive_over_days = 20;
    stop_at(&t, "Same");
    assert!(t.store().run_maintenance(&set, true).is_err());
    assert_eq!(200, t.store().stats().expect("stats").rows);
    raw_conn(&t).exec_batch("DROP TRIGGER stop").expect("drop");
    t.store().run_maintenance(&set, true).expect("maintenance");
    let left = t.store().stats().expect("stats").rows;
    assert!(left < 200);
    assert_eq!(1, count(&t, "SELECT count(*) FROM meta WHERE k = 'thin_done'"));
}

#[test]
fn maintenance_goes_on_when_the_words_cannot_be_cleaned_s22_m2() {
    let _why = br_testwhy::why!("s22 M2: when the text index could not be cleaned (full disk) the run ended there, so expired search history stayed and month files never gave free space back; the error is kept, the later steps run and the run still fails");
    let t = TempStore::new();
    let old = Utc::now() - ChronoDuration::days(40);
    synthetic(t.store(), 1100, old, "Row");
    t.store().add_history("oldquery", old, 10).expect("history");
    let month = Utc::now().format("%Y-%m").to_string();
    for _ in 0..20 {
        let mut c = screen(Utc::now(), "b.exe", "B", true);
        c.image = vec![1; 60_000];
        t.store().add_screen_capture(&c).expect("add");
    }
    t.store().exec_month_for_test(&month, "DELETE FROM kf").expect("free pages");
    let free = || t.store().query_month_i64_for_test(&month, "PRAGMA freelist_count").expect("free");
    assert!(free() > Some(100));
    raw_conn(&t)
        .exec_batch("CREATE TRIGGER full_b BEFORE INSERT ON meta WHEN new.k = 'fts_secure_delete' BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        .expect("full disk");
    let mut set = Settings::default();
    set.retention.days = 30;
    assert!(t.store().run_maintenance(&set, true).is_err());
    assert_eq!(0, count(&t, "SELECT count(*) FROM search_history"));
    assert_eq!(Some(0), free());
}

#[test]
fn a_text_index_that_cannot_be_cleaned_is_tried_twice_per_run_s22_r3() {
    let _why = br_testwhy::why!("s22 R3: when cleaning the text index failed, one maintenance run tried it up to four times, each time over the whole index with the write lock held; after a failure only the end of the run tries again");
    for stopped in [false, true] {
        let t = TempStore::new();
        synthetic(t.store(), 1100, Utc::now() - ChronoDuration::days(40), "Row");
        if stopped {
            insert_synthetic(
                t.store(),
                (0..1100).map(|i| (Utc::now() - ChronoDuration::hours(1), "gone.exe".to_string(), "Gone".to_string(), vec_seeded(i))),
                &vec_info(),
            );
            stop_at(&t, "Gone");
            assert!(matches!(t.store().purge(&PurgeScope::for_app("gone.exe")), Err(StoreError::PurgePending)));
            raw_conn(&t).exec_batch("DROP TRIGGER stop").expect("drop");
        }
        raw_conn(&t)
            .exec_batch("CREATE TABLE tries(n); CREATE TRIGGER full_b BEFORE INSERT ON meta WHEN new.k = 'fts_secure_delete' BEGIN INSERT INTO tries VALUES(1); SELECT RAISE(FAIL, 'disk full'); END")
            .expect("full disk");
        let mut set = Settings::default();
        set.retention.days = 30;
        assert!(t.store().run_maintenance(&set, true).is_err(), "stopped {stopped}");
        assert_eq!(2, count(&t, "SELECT count(*) FROM tries"), "stopped {stopped}");
        raw_conn(&t).exec_batch("DROP TRIGGER full_b").expect("drop");
        t.store().run_maintenance(&set, true).expect("maintenance");
        assert_eq!(1, count(&t, "SELECT count(*) FROM meta WHERE k = 'fts_secure_delete'"));
    }
}

#[test]
fn month_counts_read_only_the_index() {
    let _why = br_testwhy::why!("0.8.0 review R5-3: counting a month read every capture row, 470 ms at 500,000 captures while search waited; ix_captures_facets holds kind too, so the count takes 11 ms");
    let mut t = TempStore::new();
    t.close();
    let c = raw_conn(&t);
    let mut plan = c
        .prepare(
            "EXPLAIN QUERY PLAN SELECT MIN(ts), COUNT(*) FROM captures INDEXED BY ix_captures_facets
             WHERE state = 1 AND ts >= 1 AND ts < 2 AND kind <> 2 GROUP BY ts / 900000",
        )
        .expect("plan");
    assert!(plan.step().expect("step"));
    let how = plan.get_string(3).expect("text");
    assert!(how.contains("COVERING INDEX ix_captures_facets"), "{how}");
}

#[test]
fn an_index_of_an_earlier_build_is_renewed_once() {
    let _why = br_testwhy::why!("0.8.0 review R5-3: stores of earlier 0.8.0 builds kept ix_captures_facets without kind, so month counts stayed slow and a backup would refuse them; opening builds it anew once, with the same text as in a new store");
    let state = |t: &TempStore| {
        let c = raw_conn(t);
        (
            c.query_scalar_string("SELECT sql FROM sqlite_master WHERE name = 'ix_captures_facets'", &[]).expect("sql"),
            c.query_scalar_i64("PRAGMA schema_version", &[]).expect("version"),
        )
    };
    let mut t = TempStore::new();
    add_ready(t.store(), Utc::now(), "Alpha", &vec_seeded(1), "a.exe", true);
    t.close();
    let new = state(&t).0;
    for old in [
        "CREATE INDEX ix_captures_facets ON captures(ts, app_lc, app, site) WHERE state = 1",
        "SELECT 1",
    ] {
        raw_conn(&t).exec_batch(&format!("DROP INDEX ix_captures_facets; {old}")).expect("old index");
        assert_ne!(new, state(&t).0);
        t.reopen();
        t.close();
        let first = state(&t);
        assert_eq!(new, first.0);
        t.reopen();
        assert_eq!(1, t.store().facets(None, None, 10).expect("facets").apps.len());
        t.close();
        assert_eq!(first, state(&t), "the second open changes nothing");
    }
}
