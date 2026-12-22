// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Side table of the vectors, bulk deletes, the clean-stop mark and the store counters.

mod common;

use br_contracts::{CaptureKind, DataPaths, NewReplayFrame, PurgeScope, SearchMode, SearchRequest, Settings};
use br_core::{Connection, EncryptedStore};
use chrono::{DateTime, Duration as ChronoDuration, Utc};

use common::{FAKE_WEBP, TempStore, add_ready, audio, find, hex_upper, screen, vec_info, vec_seeded, vec_seeded_dim};

const TOKEN: &str = "zebrafinch";

fn raw_conn(t: &TempStore) -> Connection {
    let c = Connection::open(&DataPaths::store_db(t.home.path())).expect("open");
    c.exec_batch("PRAGMA cipher='sqlcipher'").expect("cipher");
    c.exec_batch("PRAGMA legacy=4").expect("legacy");
    c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key))).expect("key");
    c
}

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
    s.insert_synthetic(
        (0..n).map(|i| {
            (from + ChronoDuration::seconds(i64::from(i)), "bulk.exe".to_string(), format!("{title} {i}"), vec_seeded(i))
        }),
        &vec_info(),
    )
    .expect("synthetic");
}

fn token_in_text_index(t: &TempStore) -> bool {
    count(t, &format!("SELECT count(*) FROM fts_data WHERE instr(block, CAST('{TOKEN}' AS BLOB)) > 0")) > 0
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
    let keyframes = |t: &TempStore| {
        let c = Connection::open(&t.home.path().join("keyframes").join(format!("{month}.db"))).expect("kf");
        c.exec_batch("PRAGMA cipher='sqlcipher'; PRAGMA legacy=4;").expect("cipher");
        c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key))).expect("key");
        c.query_scalar_i64("SELECT count(*) FROM kf", &[]).expect("count").unwrap_or(-1)
    };
    assert_eq!(2, keyframes(&t));
    t.reopen();
    t.store().run_maintenance(&set, false).expect("sweep");
    assert_eq!(1, keyframes(&t));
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
