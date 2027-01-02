// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::fs;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use br_contracts::{
    AuditEntry, CaptureKind, DataPaths, EmbeddingInfo, Envelope, NewReplayFrame, PurgeScope,
    SearchMode, SearchRequest, Settings,
};
use br_core::{Connection, CoreJson, EncryptedStore, KeyVault, RedactedPicture, SettingsStore, StoreError};
use chrono::{Duration as ChronoDuration, Utc};

use common::{
    FAKE_WEBP, TempHome, TempStore, add_ready, audio, find, hex_upper, raw_bytes, screen, vec_info,
    vec_near, vec_seeded,
};

#[test]
fn files_are_encrypted_not_plaintext_sqlite() {
    let _why = br_testwhy::why!("documented: store.db and keyframe month DBs are SQLCipher-encrypted with no plaintext SQLite header or capture data (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    add_ready(t.store(), t0, "Acme invoice 4471 - Gmail", &vec_seeded(1), "chrome.exe", true);
    t.store().checkpoint().expect("checkpoint");

    let db = raw_bytes(&DataPaths::store_db(t.home.path()));
    assert!(!db.starts_with(b"SQLite format 3"));
    assert!(!String::from_utf8_lossy(&db).contains("Acme invoice"));

    let kf_files: Vec<_> = fs::read_dir(DataPaths::keyframes_dir(t.home.path()))
        .expect("read kf dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("db")))
        .collect();
    assert_eq!(kf_files.len(), 1);
    let kf_bytes = raw_bytes(&kf_files[0]);
    assert!(!kf_bytes.starts_with(b"SQLite format 3"));
    assert!(!String::from_utf8_lossy(&kf_bytes).contains("MARKER-PIXELS"));
}

#[test]
fn wrong_key_cannot_open() {
    let _why = br_testwhy::why!("documented: opening SQLCipher store.db with a wrong 32-byte key fails with SQLITE_NOTADB (agents.md 3.4)");
    let mut t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    add_ready(t.store(), t0, "x", &vec_seeded(1), "chrome.exe", true);
    t.close();

    let err = EncryptedStore::open(t.home.path(), || vec![0u8; 32], None)
        .err()
        .expect("expected error");
    assert!(err.is_not_a_db(), "expected SQLITE_NOTADB (26), got {err:?}");
    t.reopen();
}

#[test]
fn spike_fts5_and_vector_blobs_under_sqlite3mc_survive_reopen() {
    let _why = br_testwhy::why!("documented: FTS5 text index and vector blobs under SQLite3MC survive store close and reopen (agents.md 3.4)");
    let mut t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let v = vec_seeded(42);
    let id = add_ready(t.store(), t0, "Quarterly report draft", &v, "chrome.exe", true);
    t.reopen();

    let text = find(t.store(), "quarterly", &[], SearchMode::Text, 50, 1 << 20);
    assert_eq!(text.results.len(), 1);
    assert_eq!(text.results[0].id, id);

    let vec = find(t.store(), "anything", &v, SearchMode::Vector, 50, 1 << 20);
    assert_eq!(vec.results[0].id, id);
    assert_eq!(t.store().index().count(), 1);
    assert_eq!(t.store().stats().expect("stats").vectors, 1);
}

#[test]
fn pending_rows_are_invisible_until_embedded() {
    let _why = br_testwhy::why!("documented: unembedded screen captures stay invisible to search, get, keyframe reads, and timeline until set_embedding (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let id = t
        .store()
        .add_screen_capture(&screen(t0, "chrome.exe", "Secret pending title", true))
        .expect("add");
    assert!(find(t.store(), "secret", &[], SearchMode::Hybrid, 50, 1 << 20).results.is_empty());
    assert!(t.store().get(&id).expect("get").is_none());
    assert!(t.store().get_keyframe(&id).expect("kf").is_none());
    assert!(
        t.store()
            .timeline(t0 - ChronoDuration::days(1), t0 + ChronoDuration::days(1), 10)
            .expect("timeline")
            .is_empty()
    );
    assert_eq!(t.store().stats().expect("stats").pending_embeddings, 1);

    t.store()
        .set_embedding(&id, &vec_seeded(3), &vec_info())
        .expect("embed");
    assert_eq!(find(t.store(), "secret", &[], SearchMode::Hybrid, 50, 1 << 20).results.len(), 1);
    assert!(t.store().get(&id).expect("get").is_some());
    let kf = t.store().get_keyframe(&id).expect("kf").expect("some kf");
    assert_eq!(kf.bytes, FAKE_WEBP);
    assert_eq!(kf.mime, "image/webp");
    assert_eq!(
        t.store()
            .timeline(t0 - ChronoDuration::days(1), t0 + ChronoDuration::days(1), 10)
            .expect("timeline")
            .len(),
        1
    );
}

#[test]
fn take_does_not_hand_out_the_same_job_twice() {
    let _why = br_testwhy::why!("documented: RAM job leases prevent take_pending_embeddings from handing out the same capture job twice (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    for i in 0..5 {
        t.store()
            .add_screen_capture(&screen(t0 + ChronoDuration::seconds(i), "chrome.exe", "Some window", true))
            .expect("add");
    }
    let a = t.store().take_pending_embeddings(3).expect("take a");
    let b = t.store().take_pending_embeddings(3).expect("take b");
    assert_eq!(a.len(), 3);
    assert_eq!(b.len(), 2);
    for ja in &a {
        assert!(!b.iter().any(|jb| jb.id == ja.id));
    }
}

fn stale_screens(t: &TempStore, t0: chrono::DateTime<Utc>, n: usize) -> Vec<String> {
    t.store().ensure_embedding_space(&vec_info()).expect("space a");
    let mut ids = Vec::with_capacity(n);
    for i in 0..n {
        ids.push(
            t.store()
                .add_screen_capture(&screen(
                    t0 + ChronoDuration::seconds(i as i64),
                    "chrome.exe",
                    &format!("stale {i}"),
                    true,
                ))
                .expect("add"),
        );
    }
    let jobs = t.store().take_pending_embeddings(n).expect("take");
    assert_eq!(jobs.len(), n);
    for (i, j) in jobs.iter().enumerate() {
        t.store()
            .set_embedding(&j.id, &vec_seeded(i as i32 + 1), &vec_info())
            .expect("embed");
    }
    let mut b = vec_info();
    b.revision = "r2".to_string();
    t.store().ensure_embedding_space(&b).expect("space b");
    assert_eq!(t.store().queue_stale_vectors().expect("queue"), n);
    ids
}

fn add_pending(t: &TempStore, ts: chrono::DateTime<Utc>, title: &str) -> String {
    t.store()
        .add_screen_capture(&screen(ts, "chrome.exe", title, true))
        .expect("add")
}

#[test]
fn pending_capture_is_taken_before_1000_stale_jobs() {
    let _why = br_testwhy::why!("P0 (eb85be0): new captures waited behind re-embed backlog; take_pending_embeddings must serve fresh state-0 rows first");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(3);
    stale_screens(&t, t0, 1000);
    let new_id = add_pending(&t, t0 - ChronoDuration::minutes(1), "new capture");
    assert_eq!(t.store().stats().expect("stats").pending_new, 1);
    assert_eq!(t.store().pending_new_count().expect("count"), 1);
    assert_eq!(t.store().stats().expect("stats").pending_embeddings, 1001);

    let jobs = t.store().take_pending_embeddings(1).expect("take");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, new_id);
    assert!(jobs[0].fresh);
    let next = t.store().take_pending_embeddings(1).expect("take backlog");
    assert_eq!(next.len(), 1);
    assert!(!next[0].fresh);
}

#[test]
fn pending_captures_are_taken_newest_first() {
    let _why = br_testwhy::why!("P0 (eb85be0): fresh pending captures (state 0) must be served newest first with PendingJob.fresh true");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(1);
    let ids: Vec<String> = (0..4)
        .map(|i| add_pending(&t, t0 + ChronoDuration::seconds(i), &format!("row {i}")))
        .collect();
    let jobs = t.store().take_pending_embeddings(10).expect("take");
    let got: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
    let want: Vec<&str> = ids.iter().rev().map(String::as_str).collect();
    assert_eq!(got, want);
    assert!(jobs.iter().all(|j| j.fresh));
}

#[test]
fn stale_jobs_are_taken_newest_first() {
    let _why = br_testwhy::why!("P0 (eb85be0): backlog re-embed jobs (state != 0) must be served newest first after fresh captures with fresh false");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(1);
    let stale = stale_screens(&t, t0, 4);
    let pending = add_pending(&t, t0 - ChronoDuration::minutes(5), "pending");
    let jobs = t.store().take_pending_embeddings(10).expect("take");
    let got: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
    let mut want = vec![pending.as_str()];
    want.extend(stale.iter().rev().map(String::as_str));
    assert_eq!(got, want);
    assert!(jobs[0].fresh);
    assert!(jobs[1..].iter().all(|j| !j.fresh));
}

#[test]
fn audio_item_is_taken_before_older_stale_screens() {
    let _why = br_testwhy::why!("P0 (eb85be0): audio rows are already text-visible so they queue after fresh screens and ahead of older stale screens");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(1);
    let stale = stale_screens(&t, t0, 3);
    let pending = add_pending(&t, t0 - ChronoDuration::minutes(5), "pending");
    let audio_id = t
        .store()
        .add_audio_capture(&audio(t0 + ChronoDuration::minutes(10), "standup notes", "teams.exe"))
        .expect("add audio");
    let jobs = t.store().take_pending_embeddings(10).expect("take");
    let got: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
    let mut want = vec![pending.as_str(), audio_id.as_str()];
    want.extend(stale.iter().rev().map(String::as_str));
    assert_eq!(got, want);
    assert_eq!(jobs[1].kind, CaptureKind::Audio);
    assert!(!jobs[1].fresh, "audio rows are visible at once, so they are backlog");
    assert_eq!(t.store().stats().expect("stats").pending_new, 1);
}

#[test]
fn leased_jobs_are_skipped_with_new_order() {
    let _why = br_testwhy::why!("P0 (eb85be0): RAM job leases must still prevent duplicate delivery under the fresh-first embedding job ordering");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(1);
    let stale = stale_screens(&t, t0, 3);
    let pending: Vec<String> = (0..5)
        .map(|i| add_pending(&t, t0 + ChronoDuration::minutes(5 + i), &format!("p{i}")))
        .collect();
    let a = t.store().take_pending_embeddings(3).expect("take a");
    let b = t.store().take_pending_embeddings(3).expect("take b");
    let c = t.store().take_pending_embeddings(3).expect("take c");
    assert_eq!((a.len(), b.len(), c.len()), (3, 3, 2));
    assert!(a.iter().all(|j| j.fresh));
    let mut seen = std::collections::HashSet::new();
    for j in a.iter().chain(&b).chain(&c) {
        assert!(seen.insert(j.id.clone()), "{} handed out twice", j.id);
    }
    assert!(pending.iter().chain(&stale).all(|id| seen.contains(id)));
    assert!(t.store().take_pending_embeddings(3).expect("leased").is_empty());
}

#[test]
fn take_pending_query_plan_uses_state_index() {
    let _why = br_testwhy::why!("P0 (eb85be0): take_pending_embeddings must use ix_captures_state_ts without a temp B-tree sort over backlog");
    let t = TempStore::new();
    let plan = t.store().take_pending_query_plan_for_test().expect("plan");
    assert!(plan.contains("ix_captures_state_ts"), "plan: {plan}");
    assert!(!plan.contains("TEMP B-TREE"), "plan: {plan}");
}

#[test]
#[ignore = "perf: 20,000 stale jobs; run by hand on the dev PC"]
fn take_with_20000_stale_jobs_is_fast() {
    let _why = br_testwhy::why!("P0 (eb85be0): taking fresh captures ahead of 20,000 stale re-embed jobs must stay under 50 ms via ix_captures_state_ts");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::days(1);
    stale_screens(&t, t0, 20_000);
    for i in 0..10 {
        add_pending(&t, t0 + ChronoDuration::hours(2) + ChronoDuration::seconds(i), "new");
    }
    let started = std::time::Instant::now();
    let jobs = t.store().take_pending_embeddings(8).expect("take");
    let took = started.elapsed();
    assert_eq!(jobs.len(), 8);
    assert!(jobs.iter().all(|j| j.fresh));
    assert!(took < Duration::from_millis(50), "took {took:?}");
}

#[test]
fn nsfw_drop_leaves_no_trace() {
    let _why = br_testwhy::why!("documented: NSFW drop_capture removes capture, keyframe, FTS, and job with no trace and ignores late set_embedding (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let mut cap = screen(t0, "chrome.exe", "Dropped frame title", true);
    cap.image = b"DROPPED-IMAGE-BYTES-xxxxxxxx".to_vec();
    let id = t.store().add_screen_capture(&cap).expect("add");
    t.store().take_pending_embeddings(5).expect("take");
    t.store().drop_capture(&id, "nsfw").expect("drop");
    t.store().checkpoint().expect("cp");

    assert!(t.store().get(&id).expect("get").is_none());
    assert!(t.store().get_keyframe(&id).expect("kf").is_none());
    assert!(find(t.store(), "dropped", &[], SearchMode::Hybrid, 50, 1 << 20).results.is_empty());
    assert!(t.store().take_pending_embeddings(5).expect("take").is_empty());
    let st = t.store().stats().expect("stats");
    assert_eq!(st.rows, 0);
    assert_eq!(st.pending_embeddings, 0);
    assert_eq!(st.vectors, 0);

    t.store()
        .set_embedding(&id, &vec_seeded(1), &vec_info())
        .expect("late embed");
    assert!(t.store().get(&id).expect("get").is_none());
    assert_eq!(t.store().index().count(), 0);
    assert_eq!(
        t.store()
            .count_purge(&PurgeScope {
                kind: "all".to_string(),
                from: None,
                to: None,
                app: None,
                site: None,
                id: None,
            })
            .expect("count"),
        0
    );
}

#[test]
fn failed_embedding_stays_invisible() {
    let _why = br_testwhy::why!("documented: fail_embedding keeps a capture hidden from get and removes it from pending embedding jobs (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let id = t
        .store()
        .add_screen_capture(&screen(t0, "chrome.exe", "Failure case", true))
        .expect("add");
    t.store().fail_embedding(&id, "decode").expect("fail");
    assert!(t.store().get(&id).expect("get").is_none());
    assert!(t.store().take_pending_embeddings(5).expect("take").is_empty());
}

#[test]
fn keep_keyframe_false_deletes_image_after_embedding() {
    let _why = br_testwhy::why!("documented: keep_keyframe false deletes the stored keyframe image once embedding completes (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let id = add_ready(t.store(), t0, "No keyframe kept", &vec_seeded(9), "chrome.exe", false);
    assert!(t.store().get_keyframe(&id).expect("kf").is_none());
    assert!(!t.store().get(&id).expect("get").expect("some").has_thumb);
}

#[test]
fn audio_is_text_searchable_at_once_and_gets_a_job() {
    let _why = br_testwhy::why!("documented: audio captures are text-searchable immediately with <=300-char snippet and still receive an embedding job (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let text = format!(
        "{}the Acme budget meeting moved to Friday {}",
        "filler words here ".repeat(40),
        "more filler ".repeat(40)
    );
    let id = t
        .store()
        .add_audio_capture(&audio(t0, &text, "teams.exe"))
        .expect("add audio");
    let resp = find(t.store(), "budget", &[], SearchMode::Text, 50, 1 << 20);
    assert_eq!(resp.results.len(), 1);
    let r = &resp.results[0];
    assert_eq!(r.id, id);
    assert_eq!(r.kind, CaptureKind::Audio);
    assert_eq!(r.duration_s, Some(4));
    assert!(r.snippet.chars().count() <= 300);
    assert!(r.snippet.contains("budget"));

    let jobs = t.store().take_pending_embeddings(5).expect("take");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].kind, CaptureKind::Audio);
    assert_eq!(jobs[0].text.as_deref(), Some(text.as_str()));
    assert_eq!(t.store().get(&id).expect("get").expect("some").text, text);
}

#[test]
fn screen_ocr_text_is_searchable_snippeted_and_returned() {
    let _why = br_testwhy::why!("documented: screen OCR text stays hidden until embedded, then becomes text-searchable with <=300-char snippet and falls back to title (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let ocr = format!(
        "{}Quarterly zebra forecast for Northwind {}",
        "lorem ipsum ".repeat(40),
        "dolor sit ".repeat(40)
    );
    let mut cap = screen(t0, "chrome.exe", "Report - Excel", true);
    cap.text = Some(ocr.clone());
    let id = t.store().add_screen_capture(&cap).expect("add");
    let mut plain_cap = screen(t0 + ChronoDuration::seconds(5), "chrome.exe", "Zebra notes", true);
    plain_cap.text = Some("  ".to_string());
    let plain = t.store().add_screen_capture(&plain_cap).expect("add plain");

    assert!(find(t.store(), "northwind", &[], SearchMode::Text, 50, 1 << 20).results.is_empty());
    t.store().set_embedding(&id, &vec_seeded(4), &vec_info()).expect("embed");
    t.store().set_embedding(&plain, &vec_seeded(5), &vec_info()).expect("embed");

    let hits = find(t.store(), "northwind", &[], SearchMode::Text, 50, 1 << 20).results;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, id);
    assert!(hits[0].snippet.contains("Northwind"));
    assert!(hits[0].snippet.chars().count() <= 300);

    let both = find(t.store(), "zebra", &[], SearchMode::Text, 50, 1 << 20).results;
    assert_eq!(both.len(), 2);
    assert_eq!(
        both.iter().find(|x| x.id == plain).expect("plain").snippet,
        "Zebra notes"
    );
    assert_eq!(t.store().get(&id).expect("get").expect("some").text, ocr);
    assert_eq!(
        t.store().get(&plain).expect("get").expect("some").text,
        "Zebra notes"
    );
}

#[test]
fn hybrid_ranking_fuses_text_and_vector() {
    let _why = br_testwhy::why!("documented: hybrid search fuses FTS5 text and vector hits via normalized RRF in 0..=1 descending order (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let target = vec_seeded(100);
    let a = add_ready(t.store(), t0, "Acme invoice 4471", &target, "chrome.exe", true);
    let b = add_ready(
        t.store(),
        t0 + ChronoDuration::minutes(1),
        "Acme newsletter",
        &vec_seeded(200),
        "chrome.exe",
        true,
    );
    let c = add_ready(
        t.store(),
        t0 + ChronoDuration::minutes(2),
        "Holiday photos",
        &vec_near(&target, 5),
        "chrome.exe",
        true,
    );
    for i in 0..30 {
        add_ready(
            t.store(),
            t0 + ChronoDuration::minutes(3 + i),
            &format!("Unrelated {i}"),
            &vec_seeded(1000 + i as i32),
            "chrome.exe",
            true,
        );
    }
    let r = find(t.store(), "acme invoice", &target, SearchMode::Hybrid, 50, 1 << 20);
    assert_eq!(r.results[0].id, a);
    assert!((r.results[0].score - 1.0).abs() < 0.001);
    assert!(r.results.iter().any(|x| x.id == b));
    assert!(r.results.iter().any(|x| x.id == c));
    for x in &r.results {
        assert!((0.0..=1.0).contains(&x.score));
    }
    for w in r.results.windows(2) {
        assert!(w[0].score >= w[1].score);
    }
    assert!(
        !find(t.store(), "acme invoice", &target, SearchMode::Text, 50, 1 << 20)
            .results
            .iter()
            .any(|x| x.id == c)
    );
    assert!(
        find(t.store(), "zzz", &target, SearchMode::Vector, 50, 1 << 20)
            .results
            .iter()
            .take(2)
            .any(|x| x.id == c)
    );
}

#[test]
fn search_filters_time_app_and_kind() {
    let _why = br_testwhy::why!("documented: search enforces from/to time bounds, case-insensitive app filter, and CaptureKind filter (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let v = vec_seeded(7);
    let early = add_ready(t.store(), t0, "report alpha", &v, "word.exe", true);
    let late = add_ready(
        t.store(),
        t0 + ChronoDuration::hours(1),
        "report beta",
        &v,
        "excel.exe",
        true,
    );
    let aud = t
        .store()
        .add_audio_capture(&audio(
            t0 + ChronoDuration::minutes(30),
            "the report is late",
            "teams.exe",
        ))
        .expect("audio");
    let run = |req: SearchRequest| -> Vec<String> {
        t.store()
            .search(&req, &v, 50, 1 << 20)
            .expect("search")
            .results
            .into_iter()
            .map(|h| h.id)
            .collect()
    };
    assert_eq!(
        run(SearchRequest {
            q: "report".to_string(),
            limit: None,
            offset: None,
            from: Some(t0 + ChronoDuration::minutes(45)),
            to: None,
            app: None,
            kind: None,
            mode: SearchMode::Hybrid,
            site: None,
        }),
        vec![late]
    );
    assert_eq!(
        run(SearchRequest {
            q: "report".to_string(),
            limit: None,
            offset: None,
            from: None,
            to: None,
            app: Some("WORD.EXE".to_string()),
            kind: None,
            mode: SearchMode::Hybrid,
            site: None,
        }),
        vec![early]
    );
    assert_eq!(
        run(SearchRequest {
            q: "report".to_string(),
            limit: None,
            offset: None,
            from: None,
            to: None,
            app: None,
            kind: Some(vec![CaptureKind::Audio]),
            mode: SearchMode::Hybrid,
            site: None,
        }),
        vec![aud]
    );
    assert!(
        run(SearchRequest {
            q: "report".to_string(),
            limit: None,
            offset: None,
            from: None,
            to: None,
            app: Some("nothere.exe".to_string()),
            kind: None,
            mode: SearchMode::Hybrid,
            site: None,
        })
        .is_empty()
    );
}

#[test]
fn max_response_bytes_trims_from_the_end_and_sets_truncated() {
    let _why = br_testwhy::why!("documented: maxResponseBytes trims search results from the end to fit the JSON envelope and sets truncated and has_more (agents.md 2.2)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    for i in 0..40 {
        add_ready(
            t.store(),
            t0 + ChronoDuration::seconds(i),
            &format!("Common title number {i}{}", "x".repeat(200)),
            &vec_seeded(i as i32),
            "chrome.exe",
            true,
        );
    }
    let req = SearchRequest {
        q: "common".to_string(),
        limit: Some(40),
        offset: None,
        from: None,
        to: None,
        app: None,
        kind: None,
        mode: SearchMode::Hybrid,
        site: None,
    };
    let full = t.store().search(&req, &[], 40, 1 << 20).expect("full");
    assert_eq!(full.count, 40);
    assert!(!full.truncated);
    assert!(!full.has_more);

    let cut = t.store().search(&req, &[], 40, 4096).expect("cut");
    assert!(cut.truncated);
    assert!(cut.has_more);
    assert!(cut.count < 40);
    let full_ids: Vec<&str> = full.results.iter().take(cut.count as usize).map(|x| x.id.as_str()).collect();
    let cut_ids: Vec<&str> = cut.results.iter().map(|x| x.id.as_str()).collect();
    assert_eq!(full_ids, cut_ids);
    let json = Envelope::ok_raw(&CoreJson::to_string(&cut).expect("json"));
    assert!(json.len() <= 4096);
}

#[test]
fn offset_paging_applies_byte_budget_per_page_and_respects_max_results() {
    let _why = br_testwhy::why!("3228960: search offset paging applies the byte budget per page, respects max_results, and validates offset in 0..=10000");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    for i in 0..25 {
        add_ready(
            t.store(),
            t0 + ChronoDuration::seconds(i),
            &format!("Paged item {i:02} {}", "y".repeat(220)),
            &vec_seeded(i as i32),
            "chrome.exe",
            true,
        );
    }

    let max_results = 20;
    let baseline = t
        .store()
        .search(
            &SearchRequest {
                q: "paged".to_string(),
                limit: Some(max_results),
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: SearchMode::Text,
                site: None,
            },
            &[],
            max_results,
            1 << 20,
        )
        .expect("baseline");
    assert_eq!(baseline.count, 20);
    assert!(!baseline.has_more);
    let expected_ids: Vec<String> = baseline.results.iter().map(|h| h.id.clone()).collect();

    let mut collected: Vec<String> = Vec::new();
    let mut offset = 0i32;
    let mut pages = 0usize;
    loop {
        pages += 1;
        assert!(pages <= 20, "pagination did not terminate");
        let page = t
            .store()
            .search(
                &SearchRequest {
                    q: "paged".to_string(),
                    limit: Some(10),
                    offset: Some(offset),
                    from: None,
                    to: None,
                    app: None,
                    kind: None,
                    mode: SearchMode::Text,
                    site: None,
                },
                &[],
                max_results,
                4096,
            )
            .expect("page");
        let wire = Envelope::ok_raw(&CoreJson::to_string(&page).expect("json"));
        assert!(wire.len() <= 4096, "page exceeded budget: {}", wire.len());
        assert!(page.count > 0, "expected progress at offset {offset}");
        collected.extend(page.results.iter().map(|h| h.id.clone()));
        offset += page.count;
        if !page.has_more {
            break;
        }
    }
    assert!(pages >= 3, "expected multiple pages under 4096-byte budget");
    assert_eq!(collected, expected_ids);

    let past = t
        .store()
        .search(
            &SearchRequest {
                q: "paged".to_string(),
                limit: Some(10),
                offset: Some(max_results),
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: SearchMode::Text,
                site: None,
            },
            &[],
            max_results,
            4096,
        )
        .expect("past");
    assert_eq!(past.count, 0);
    assert!(past.results.is_empty());
    assert!(!past.has_more);

    let ok0 = br_core::CommandProcessor::parse_search(r#"{"q":"paged","offset":0}"#, 20, 50)
        .expect("offset 0");
    assert_eq!(ok0.offset, Some(0));
    let ok_max = br_core::CommandProcessor::parse_search(r#"{"q":"paged","offset":10000}"#, 20, 50)
        .expect("offset 10000");
    assert_eq!(ok_max.offset, Some(10_000));
    for bad in [
        r#"{"q":"paged","offset":-1}"#,
        r#"{"q":"paged","offset":10001}"#,
        r#"{"q":"paged","offset":"5"}"#,
        r#"{"q":"paged","offset":null}"#,
    ] {
        assert_eq!(
            br_core::CommandProcessor::parse_search(bad, 20, 50).unwrap_err(),
            "Invalid offset.",
            "input: {bad}"
        );
    }
}

#[test]
fn purge_scopes_and_wal_truncate() {
    let _why = br_testwhy::why!("documented: purge last/id/site/app/range delete matching rows, clear vector index, and truncate store.db-wal to 0 bytes (agents.md 3.4)");
    let t = TempStore::new();
    let now = Utc::now();
    let old = add_ready(t.store(), now - ChronoDuration::hours(3), "old one", &vec_seeded(1), "a.exe", true);
    let mid = add_ready(t.store(), now - ChronoDuration::hours(2), "mid one", &vec_seeded(2), "b.exe", true);
    let recent = add_ready(t.store(), now - ChronoDuration::minutes(5), "recent one", &vec_seeded(3), "a.exe", true);
    let s1 = add_site(t.store(), now - ChronoDuration::hours(1), "site one", &vec_seeded(4), "github.com");
    let s2 = add_site(t.store(), now - ChronoDuration::minutes(59), "site two", &vec_seeded(5), "github.com");
    let s3 = add_site(t.store(), now - ChronoDuration::minutes(58), "site three", &vec_seeded(6), "gitlab.com");

    assert_eq!(t.store().count_purge(&PurgeScope::last(ChronoDuration::minutes(10))).expect("c"), 1);
    assert_eq!(t.store().purge(&PurgeScope::last(ChronoDuration::minutes(10))).expect("p"), 1);
    assert!(t.store().get(&recent).expect("g").is_none());
    let mut wal = DataPaths::store_db(t.home.path()).into_os_string();
    wal.push("-wal");
    assert_eq!(fs::metadata(&wal).map(|m| m.len()).unwrap_or(0), 0);

    assert_eq!(t.store().count_purge(&PurgeScope::for_id(&s1)).expect("c"), 1);
    assert_eq!(t.store().purge(&PurgeScope::for_id(&s1)).expect("p"), 1);
    assert!(t.store().get(&s1).expect("g").is_none());
    assert_eq!(t.store().purge(&PurgeScope::for_site("WWW.github.com")).expect("p"), 1);
    assert!(t.store().get(&s2).expect("g").is_none());
    assert!(t.store().get(&s3).expect("g").is_some());
    assert_eq!(t.store().purge(&PurgeScope::for_id("s_nope")).expect("p"), 0);
    assert_eq!(t.store().purge(&PurgeScope::for_id(&s3)).expect("p"), 1);

    assert_eq!(t.store().purge(&PurgeScope::for_app("B.EXE")).expect("p"), 1);
    assert!(t.store().get(&mid).expect("g").is_none());
    assert_eq!(
        t.store()
            .purge(&PurgeScope::range(
                now - ChronoDuration::hours(4),
                now - ChronoDuration::minutes(150),
            ))
            .expect("p"),
        1
    );
    assert!(t.store().get(&old).expect("g").is_none());
    assert_eq!(t.store().stats().expect("s").rows, 0);
    assert_eq!(t.store().index().count(), 0);
    assert_eq!(t.store().purge(&PurgeScope::last(ChronoDuration::zero())).expect("p"), 0);
}

#[test]
fn retention_deletes_old_rows_and_old_month_files() {
    let _why = br_testwhy::why!("documented: retention.days maintenance deletes expired captures, audit entries, and empty old keyframe month files (agents.md 3.4)");
    let t = TempStore::new();
    let now = Utc::now();
    let ancient = add_ready(t.store(), now - ChronoDuration::days(100), "ancient", &vec_seeded(1), "chrome.exe", true);
    let fresh = add_ready(t.store(), now - ChronoDuration::days(1), "fresh", &vec_seeded(2), "chrome.exe", true);
    let old_month = (now - ChronoDuration::days(100)).format("%Y-%m").to_string();
    let old_file = DataPaths::keyframes_dir(t.home.path()).join(format!("{old_month}.db"));
    assert!(old_file.exists());
    t.store()
        .append_audit(&AuditEntry {
            ts: now - ChronoDuration::days(100),
            pipe: "ipc".to_string(),
            client_pid: 1,
            client_image: "x".to_string(),
            verb: "search".to_string(),
            result_count: 0,
            query_sha256: String::new(),
        })
        .expect("audit");
    let mut s = Settings::default();
    s.retention.days = 30;
    t.store().run_maintenance(&s, true).expect("maint");
    assert!(t.store().get(&ancient).expect("g").is_none());
    assert!(t.store().get(&fresh).expect("g").is_some());
    assert!(!old_file.exists());
    assert!(t.store().read_audit(10).expect("audit").is_empty());
}

#[test]
fn embedding_space_dim_truncation_and_model_change() {
    let _why = br_testwhy::why!("documented: lowering dim truncates vectors in place while model change defers re-embedding to opt-in queue_stale_vectors (agents.md 3.4, 1c31ecf)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let v = vec_seeded(11);
    let id = add_ready(t.store(), t0, "space test", &v, "chrome.exe", true);
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    assert_eq!(t.store().stats().expect("s").pending_embeddings, 0);

    let mut lower = vec_info();
    lower.dim = 256;
    t.store().ensure_embedding_space(&lower).expect("lower");
    assert_eq!(t.store().stats().expect("s").pending_embeddings, 0);
    let r = find(t.store(), "q", &v[..256], SearchMode::Vector, 10, 1 << 20);
    assert_eq!(r.results.len(), 1);
    assert_eq!(r.results[0].id, id);
    let r2 = find(t.store(), "q", &v, SearchMode::Vector, 10, 1 << 20);
    assert_eq!(r2.results.len(), 1);
    assert_eq!(r2.results[0].id, id);

    let no_kf = add_ready(
        t.store(),
        t0 + ChronoDuration::minutes(1),
        "no keyframe",
        &vec_seeded(12),
        "chrome.exe",
        false,
    );
    t.store()
        .ensure_embedding_space(&EmbeddingInfo {
            model_id: "siglip2".to_string(),
            revision: "r1".to_string(),
            dim: 768,
            text_revision: None,
            text_only: false,
        })
        .expect("new model");
    assert_eq!(t.store().stats().expect("s").pending_embeddings, 0);
    assert_eq!(t.store().count_stale_vectors().expect("stale"), 1);
    assert_eq!(t.store().queue_stale_vectors().expect("queue"), 1);
    assert_eq!(t.store().stats().expect("s").pending_embeddings, 1);
    let jobs = t.store().take_pending_embeddings(10).expect("jobs");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, id);
    assert!(find(t.store(), "q", &v, SearchMode::Vector, 10, 1 << 20).results.is_empty());
    assert!(t.store().get(&no_kf).expect("g").is_some());
    assert_eq!(find(t.store(), "keyframe", &[], SearchMode::Text, 10, 1 << 20).results.len(), 1);
}

#[test]
fn audit_round_trip_newest_first() {
    let _why = br_testwhy::why!("documented: encrypted audit log appends and returns entries newest first with client metadata and query hash (agents.md 3.4)");
    let t = TempStore::new();
    t.store()
        .append_audit(&AuditEntry {
            ts: Utc::now(),
            pipe: "ipc".to_string(),
            client_pid: 10,
            client_image: r"C:\a.exe".to_string(),
            verb: "connect".to_string(),
            result_count: 0,
            query_sha256: String::new(),
        })
        .expect("a1");
    t.store()
        .append_audit(&AuditEntry {
            ts: Utc::now(),
            pipe: "mcp".to_string(),
            client_pid: 11,
            client_image: r"C:\b.exe".to_string(),
            verb: "search".to_string(),
            result_count: 3,
            query_sha256: "abc".to_string(),
        })
        .expect("a2");
    let a = t.store().read_audit(10).expect("read");
    assert_eq!(a.len(), 2);
    assert_eq!(a[0].verb, "search");
    assert_eq!(a[0].query_sha256, "abc");
}

#[test]
fn latest_can_count_from_the_capture_that_started_a_rule() {
    let _why = br_testwhy::why!("hand check 38: waiting captures are read newest first, so a rule started by an older one got a newer one from its step latest; the step now counts from the capture that started it");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(1);
    let add = |secs: i64, title: &str| {
        let ts = t0 + ChronoDuration::seconds(secs);
        let id = t.store().add_screen_capture(&screen(ts, "chrome.exe", title, true)).expect("add");
        t.store().set_embedding(&id, &vec_seeded(secs as i32), &vec_info()).expect("embed");
        (id, ts.timestamp_millis())
    };
    let old = add(0, "old");
    let mine = add(10, "mine");
    let other_monitor = add(10, "other monitor");
    let newest = add(20, "newest");
    let ids = |n: i32, from: Option<(&str, i64)>| -> Vec<String> {
        t.store().latest(n, 1 << 20, from).expect("latest").results.into_iter().map(|h| h.id).collect()
    };
    assert_eq!(vec![newest.0.clone()], ids(1, None));
    assert_eq!(vec![mine.0.clone()], ids(1, Some((&mine.0, mine.1))));
    assert_eq!(vec![other_monitor.0.clone()], ids(1, Some((&other_monitor.0, other_monitor.1))));
    assert_eq!(vec![old.0, mine.0.clone()], ids(5, Some((&mine.0, mine.1))));
}

#[test]
fn concurrent_writes_and_searches_are_safe() {
    let _why = br_testwhy::why!("documented: concurrent writes and hybrid searches use separate reader connections safely without losing rows or index entries (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let store = t.store();
    thread::scope(|scope| {
        for w in 0..4 {
            scope.spawn(move || {
                for i in 0..30 {
                    let id = store
                        .add_screen_capture(&screen(
                            t0 + ChronoDuration::seconds(w * 100 + i),
                            "chrome.exe",
                            &format!("worker {w} item {i}"),
                            true,
                        ))
                        .expect("add");
                    store
                        .set_embedding(&id, &vec_seeded((w * 1000 + i) as i32), &vec_info())
                        .expect("embed");
                    let _ = find(store, "worker", &vec_seeded(i as i32), SearchMode::Hybrid, 10, 1 << 20);
                }
            });
        }
    });
    assert_eq!(store.stats().expect("s").rows, 120);
    assert_eq!(store.index().count(), 120);
}

#[test]
fn writes_wait_for_a_short_lock_of_another_connection() {
    let _why = br_testwhy::why!("0.8.0 L7 (concurrent_writes_and_searches_are_safe failed once with 'database is locked'): set_embedding read vecidx before its first write, so SQLite did not wait for a lock held for a moment by a reader and the capture was marked failed; transactions now take the write lock at their start");
    let t = TempStore::new();
    let s = t.store();
    let id = add_ready(s, Utc::now(), "Locked", &vec_seeded(1), "a.exe", true);
    s.mark_ocr_rev(1, &id, "old").expect("rev");
    let blocked = |write: &dyn Fn()| {
        let (held, wait) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                let c = Connection::open(&DataPaths::store_db(t.home.path())).expect("open");
                c.exec_batch("PRAGMA cipher='sqlcipher'; PRAGMA legacy=4").expect("cipher");
                c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key))).expect("key");
                c.exec_batch("BEGIN IMMEDIATE").expect("lock");
                held.send(()).expect("held");
                thread::sleep(std::time::Duration::from_millis(200));
                c.exec_batch("ROLLBACK").expect("unlock");
            });
            wait.recv().expect("wait");
            write();
        });
    };
    blocked(&|| s.set_embedding(&id, &vec_seeded(2), &vec_info()).expect("embed"));
    blocked(&|| {
        s.replace_capture_text(1, &id, "words", "new", false).expect("text");
    });
}

#[test]
fn fts_query_escapes_operators() {
    let _why = br_testwhy::why!("documented: fts_query quotes FTS5 operators into OR tokens with last-term prefix so operator characters cannot cause syntax errors (agents.md 3.4)");
    assert_eq!(
        EncryptedStore::fts_query("a AND bc").as_deref(),
        Some("\"a\" OR \"AND\" OR \"bc\"*")
    );
    assert!(EncryptedStore::fts_query("\"*() :").is_none());
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    add_ready(t.store(), t0, "C# NEAR(x) title", &vec_seeded(1), "chrome.exe", true);
    assert_eq!(find(t.store(), "NEAR( \" OR", &[], SearchMode::Text, 50, 1 << 20).results.len(), 1);
}

fn add_site(s: &EncryptedStore, ts: chrono::DateTime<Utc>, title: &str, v: &[f32], site: &str) -> String {
    let mut cap = screen(ts, "chrome.exe", title, true);
    cap.site = site.to_string();
    let id = s.add_screen_capture(&cap).expect("add");
    s.take_pending_embeddings(10).expect("take");
    s.set_embedding(&id, v, &vec_info()).expect("embed");
    id
}

#[test]
fn site_is_stored_normalised_and_filters_text_and_vector_search() {
    let _why = br_testwhy::why!("documented: captures.site stores normalised domains and filters text, vector, and hybrid search across reopen (agents.md 3.4)");
    let mut t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let gh = add_site(t.store(), t0, "Pull request 12 - review", &vec_seeded(1), "WWW.GitHub.com");
    let gl = add_site(
        t.store(),
        t0 + ChronoDuration::minutes(1),
        "Merge request 12 - review",
        &vec_seeded(2),
        "gitlab.com",
    );
    add_ready(
        t.store(),
        t0 + ChronoDuration::minutes(2),
        "review notes",
        &vec_seeded(3),
        "Code.exe",
        true,
    );
    assert_eq!(t.store().get(&gh).expect("g").expect("s").site, "github.com");
    assert_eq!(
        t.store()
            .timeline(t0 - ChronoDuration::minutes(1), t0 + ChronoDuration::minutes(5), 10)
            .expect("tl")
            .into_iter()
            .find(|m| m.id == gh)
            .expect("gh")
            .site,
        "github.com"
    );

    let text = t
        .store()
        .search(
            &SearchRequest {
                q: "review".to_string(),
                limit: Some(50),
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: SearchMode::Text,
                site: Some("github.com".to_string()),
            },
            &[],
            50,
            1 << 20,
        )
        .expect("s");
    assert_eq!(text.results.len(), 1);
    assert_eq!(text.results[0].id, gh);
    assert_eq!(text.results[0].site, "github.com");

    let vec = t
        .store()
        .search(
            &SearchRequest {
                q: "x".to_string(),
                limit: Some(50),
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: SearchMode::Vector,
                site: Some("gitlab.com".to_string()),
            },
            &vec_seeded(1),
            50,
            1 << 20,
        )
        .expect("s");
    assert_eq!(vec.results.len(), 1);
    assert_eq!(vec.results[0].id, gl);

    assert!(
        t.store()
            .search(
                &SearchRequest {
                    q: "review".to_string(),
                    limit: Some(50),
                    offset: None,
                    from: None,
                    to: None,
                    app: None,
                    kind: None,
                    mode: SearchMode::Hybrid,
                    site: Some("nowhere.org".to_string()),
                },
                &vec_seeded(1),
                50,
                1 << 20,
            )
            .expect("s")
            .results
            .is_empty()
    );

    t.reopen();
    let vec2 = t
        .store()
        .search(
            &SearchRequest {
                q: "x".to_string(),
                limit: Some(50),
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: SearchMode::Vector,
                site: Some("github.com".to_string()),
            },
            &vec_seeded(2),
            50,
            1 << 20,
        )
        .expect("s");
    assert_eq!(vec2.results.len(), 1);
    assert_eq!(vec2.results[0].id, gh);
}

#[test]
fn facets_count_apps_and_sites_in_the_window() {
    let _why = br_testwhy::why!("documented: facets aggregates app and site counts within optional time bounds and honors limit (agents.md 2.2)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    add_site(t.store(), t0, "a", &vec_seeded(1), "github.com");
    add_site(t.store(), t0 + ChronoDuration::minutes(1), "b", &vec_seeded(2), "github.com");
    add_site(t.store(), t0 + ChronoDuration::minutes(2), "c", &vec_seeded(3), "gitlab.com");
    add_ready(t.store(), t0 + ChronoDuration::minutes(3), "d", &vec_seeded(4), "Code.exe", true);
    t.store()
        .add_audio_capture(&audio(t0 - ChronoDuration::hours(30), "old standup", "teams.exe"))
        .expect("audio");
    let f = t.store().facets(None, None, 10).expect("facets");
    let apps: Vec<(&str, i32)> = f.apps.iter().map(|a| (a.name.as_str(), a.count)).collect();
    let sites: Vec<(&str, i32)> = f.sites.iter().map(|a| (a.name.as_str(), a.count)).collect();
    assert_eq!(apps, vec![("chrome.exe", 3), ("Code.exe", 1), ("teams.exe", 1)]);
    assert_eq!(sites, vec![("github.com", 2), ("gitlab.com", 1)]);

    let f2 = t
        .store()
        .facets(Some(t0 + ChronoDuration::minutes(1)), Some(t0 + ChronoDuration::hours(1)), 10)
        .expect("f2");
    let apps2: Vec<(&str, i32)> = f2.apps.iter().map(|a| (a.name.as_str(), a.count)).collect();
    assert_eq!(apps2, vec![("chrome.exe", 2), ("Code.exe", 1)]);
    assert_eq!(t.store().facets(None, None, 1).expect("f1").apps.len(), 1);
}

#[test]
fn search_history_is_newest_first_deduplicated_capped_and_encrypted() {
    let _why = br_testwhy::why!("documented: encrypted search_history deduplicates trimmed queries newest-first, caps count, and respects range purge (agents.md 3.4)");
    let mut t = TempStore::new();
    let now = Utc::now();
    t.store().add_history("acme invoice", now - ChronoDuration::minutes(3), 3).expect("h");
    t.store().add_history("tokyo flight", now - ChronoDuration::minutes(2), 3).expect("h");
    t.store().add_history("  acme invoice ", now - ChronoDuration::minutes(1), 3).expect("h");
    let h: Vec<String> = t.store().history(10).expect("h").into_iter().map(|x| x.q).collect();
    assert_eq!(h, vec!["acme invoice", "tokyo flight"]);

    t.store().add_history("standup", now, 3).expect("h");
    t.store().add_history("budget", now + ChronoDuration::seconds(1), 3).expect("h");
    let h: Vec<String> = t.store().history(10).expect("h").into_iter().map(|x| x.q).collect();
    assert_eq!(h, vec!["budget", "standup", "acme invoice"]);

    t.store().checkpoint().expect("cp");
    let raw = String::from_utf8_lossy(&raw_bytes(&DataPaths::store_db(t.home.path()))).into_owned();
    assert!(!raw.contains("tokyo"));
    assert!(!raw.contains("budget"));

    assert_eq!(t.store().delete_history(Some("standup")).expect("d"), 1);
    let h: Vec<String> = t.store().history(10).expect("h").into_iter().map(|x| x.q).collect();
    assert_eq!(h, vec!["budget", "acme invoice"]);

    t.store()
        .purge(&PurgeScope::range(
            now - ChronoDuration::seconds(30),
            now + ChronoDuration::minutes(1),
        ))
        .expect("p");
    let h: Vec<String> = t.store().history(10).expect("h").into_iter().map(|x| x.q).collect();
    assert_eq!(h, vec!["acme invoice"]);

    t.reopen();
    assert_eq!(t.store().history(10).expect("h").len(), 1);
    assert_eq!(t.store().delete_history(None).expect("d"), 1);
    assert!(t.store().history(10).expect("h").is_empty());
}

#[test]
fn schema_1_store_gains_site_and_history_on_open() {
    let _why = br_testwhy::why!("documented: schema-1 store migrates in place on open to add captures.site and search_history without rewriting data (agents.md 3.4)");
    let mut t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let id = add_ready(t.store(), t0, "Acme invoice", &vec_seeded(1), "chrome.exe", true);
    t.close();

    {
        let c = Connection::open(&DataPaths::store_db(t.home.path())).expect("raw open");
        c.exec_batch("PRAGMA cipher='sqlcipher'").expect("c");
        c.exec_batch("PRAGMA legacy=4").expect("l");
        c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key))).expect("k");
        c.exec_batch("DROP INDEX ix_captures_site").expect("drop idx");
        c.exec_batch("DROP INDEX ix_captures_facets; DROP TRIGGER vectors_side_added; DROP TRIGGER vectors_side_changed; DROP TRIGGER vectors_side_deleted; DROP TABLE vecidx; DELETE FROM meta WHERE k='vecidx'").expect("drop side table");
        c.exec_batch("ALTER TABLE captures DROP COLUMN site").expect("drop col");
        c.exec_batch("DROP TABLE search_history").expect("drop hist");
        c.exec_batch("UPDATE meta SET v='1' WHERE k='schema'").expect("v1");
    }

    t.reopen();
    assert_eq!(t.store().get(&id).expect("g").expect("s").site, "");
    assert_eq!(find(t.store(), "acme", &vec_seeded(1), SearchMode::Hybrid, 50, 1 << 20).results.len(), 1);
    t.store().add_history("acme", Utc::now(), 10).expect("h");
    assert_eq!(t.store().history(10).expect("h").len(), 1);
}

#[test]
fn transaction_left_open_by_a_failed_begin_does_not_wedge_writes() {
    let _why = br_testwhy::why!("documented: BeginWrite rolls back any transaction left open by a failed BEGIN so subsequent writes do not wedge (agents.md 3.4)");
    let mut t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    t.store().begin_raw_for_test().expect("raw begin");
    let id = add_ready(t.store(), t0, "after the wedge", &vec_seeded(3), "chrome.exe", true);
    assert_eq!(
        find(t.store(), "wedge", &[], SearchMode::Text, 50, 1 << 20).results[0].id,
        id
    );
    t.store()
        .add_audio_capture(&audio(t0 + ChronoDuration::minutes(1), "spoken words", "teams.exe"))
        .expect("audio");
    t.reopen();
    assert_eq!(
        find(t.store(), "wedge", &[], SearchMode::Text, 50, 1 << 20).results[0].id,
        id
    );
    assert_eq!(find(t.store(), "spoken", &[], SearchMode::Text, 50, 1 << 20).results.len(), 1);
}

#[test]
fn native_callback_warm_up_runs_without_a_store() {
    let _why = br_testwhy::why!("documented: warm_native_callbacks runs idempotently without an open store before ACG locks down JIT (agents.md 3.1)");
    EncryptedStore::warm_native_callbacks().expect("warm 1");
    EncryptedStore::warm_native_callbacks().expect("warm 2");
}

fn replay_frame(t0: chrono::DateTime<Utc>, replay: &str, offset_ms: i32, title: &str) -> NewReplayFrame {
    NewReplayFrame {
        ts: t0 + ChronoDuration::milliseconds(i64::from(offset_ms)),
        replay_id: replay.to_string(),
        offset_ms,
        app: "game.exe".to_string(),
        title: title.to_string(),
        monitor: 0,
        width: 1920,
        height: 1080,
        image: FAKE_WEBP.to_vec(),
        image_mime: "image/webp".to_string(),
        site: String::new(),
        captured_at: None,
    }
}

fn add_ready_replay(t: &TempStore, f: &NewReplayFrame, v: &[f32]) -> String {
    let id = t.store().add_replay_frame(f).expect("add replay");
    let jobs = t.store().take_pending_embeddings(10).expect("take");
    let job = jobs.iter().find(|j| j.id == id).expect("job");
    assert_eq!(job.kind, CaptureKind::Replay);
    assert!(job.image.is_some());
    t.store().set_embedding(&id, v, &vec_info()).expect("embed");
    id
}

#[test]
fn replay_frames_are_searchable_by_kind_and_carry_offset() {
    let _why = br_testwhy::why!("documented: replay frames are searchable by CaptureKind::Replay in hybrid/vector search and carry replay_id and offset_ms (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(1);
    let v = vec_seeded(11);
    let screen_id = add_ready(t.store(), t0, "boss fight", &v, "game.exe", true);
    let frame = add_ready_replay(&t, &replay_frame(t0, "20261112T100000Z", 15000, "boss fight"), &v);

    let all = find(t.store(), "boss", &v, SearchMode::Hybrid, 50, 1 << 20).results;
    assert!(all.iter().any(|h| h.id == screen_id));
    let hit = all.iter().find(|h| h.id == frame).expect("frame hit");
    assert_eq!(hit.kind, CaptureKind::Replay);
    assert_eq!(hit.replay_id.as_deref(), Some("20261112T100000Z"));
    assert_eq!(hit.replay_offset_ms, Some(15000));
    assert!(all.iter().find(|h| h.id == screen_id).expect("s").replay_id.is_none());

    let replay_only = t
        .store()
        .search(
            &SearchRequest {
                q: "boss".to_string(),
                limit: None,
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: Some(vec![CaptureKind::Replay]),
                mode: SearchMode::Hybrid,
                site: None,
            },
            &v,
            50,
            1 << 20,
        )
        .expect("s");
    assert_eq!(replay_only.results.len(), 1);
    assert_eq!(replay_only.results[0].id, frame);

    let replay_vec = t
        .store()
        .search(
            &SearchRequest {
                q: "boss".to_string(),
                limit: None,
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: Some(vec![CaptureKind::Replay]),
                mode: SearchMode::Vector,
                site: None,
            },
            &v,
            50,
            1 << 20,
        )
        .expect("s");
    assert_eq!(replay_vec.results.len(), 1);
    assert_eq!(replay_vec.results[0].id, frame);

    let screen_only = t
        .store()
        .search(
            &SearchRequest {
                q: "boss".to_string(),
                limit: None,
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: Some(vec![CaptureKind::Screen]),
                mode: SearchMode::Hybrid,
                site: None,
            },
            &v,
            50,
            1 << 20,
        )
        .expect("s");
    assert!(!screen_only.results.iter().any(|h| h.id == frame));

    let d = t.store().get(&frame).expect("g").expect("some");
    assert_eq!(d.kind, CaptureKind::Replay);
    assert_eq!(d.replay_offset_ms, Some(15000));
    assert!(t.store().get_keyframe(&frame).expect("kf").is_some());
}

#[test]
fn timeline_skips_replay_frames_and_delete_removes_them() {
    let _why = br_testwhy::why!("documented: timeline excludes replay frames and delete_replay_frames removes all rows for a replay_id from store and search (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(1);
    let v = vec_seeded(12);
    let scr = add_ready(t.store(), t0, "lobby", &v, "game.exe", true);
    let a = add_ready_replay(&t, &replay_frame(t0, "rA", 0, "lobby"), &v);
    add_ready_replay(&t, &replay_frame(t0, "rA", 5000, "lobby"), &v);
    let b = add_ready_replay(&t, &replay_frame(t0, "rB", 0, "lobby"), &v);

    let tl: Vec<String> = t
        .store()
        .timeline(t0 - ChronoDuration::hours(1), t0 + ChronoDuration::hours(1), 50)
        .expect("tl")
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(tl, vec![scr]);
    assert_eq!(t.store().delete_replay_frames("rA").expect("del"), 2);
    assert!(t.store().get(&a).expect("g").is_none());
    assert!(t.store().get(&b).expect("g").is_some());
    assert_eq!(t.store().delete_replay_frames("rA").expect("del"), 0);
    assert!(
        !find(t.store(), "lobby", &v, SearchMode::Hybrid, 50, 1 << 20)
            .results
            .iter()
            .any(|h| h.id == a)
    );
}

#[test]
fn migration_is_idempotent_and_keeps_frames() {
    let _why = br_testwhy::why!("documented: store Migrate is idempotent across repeated reopens and preserves replay_frames metadata (agents.md 3.4)");
    let mut t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(1);
    let f = add_ready_replay(&t, &replay_frame(t0, "rC", 2500, "map"), &vec_seeded(13));
    t.reopen();
    t.reopen();
    assert_eq!(t.store().get(&f).expect("g").expect("s").replay_offset_ms, Some(2500));
}

#[test]
fn embedding_leases_hold_jobs_back_until_they_expire() {
    let _why = br_testwhy::why!("documented: RAM embedding job leases default to 120 s and hold jobs back until lease expiry (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::minutes(30);
    assert_eq!(t.store().embedding_lease_timeout(), Duration::from_secs(120));
    for i in 0..3 {
        t.store()
            .add_screen_capture(&screen(
                t0 + ChronoDuration::seconds(i),
                "chrome.exe",
                &format!("row {i}"),
                true,
            ))
            .expect("add");
    }
    assert_eq!(t.store().take_pending_embeddings(32).expect("take").len(), 3);
    assert!(t.store().take_pending_embeddings(32).expect("take").is_empty());

    t.store().set_embedding_lease_timeout(Duration::ZERO);
    let again = t.store().take_pending_embeddings(32).expect("take again");
    assert_eq!(again.len(), 3);

    t.store().set_embedding_lease_timeout(Duration::from_secs(120));
    assert!(t.store().take_pending_embeddings(32).expect("leased").is_empty());
    for j in &again {
        t.store()
            .set_embedding(&j.id, &vec_seeded(j.id.len() as i32), &vec_info())
            .expect("embed");
    }
    assert_eq!(t.store().stats().expect("s").pending_embeddings, 0);
}

#[test]
fn going_back_up_in_dim_queues_the_truncated_rows() {
    let _why = br_testwhy::why!("documented: raising index.dim on the same model queues rows with shorter vectors that still have keyframes via QueueShortVectors (agents.md 3.4)");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::minutes(30);
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    let kept = t
        .store()
        .add_screen_capture(&screen(t0, "chrome.exe", "kept", true))
        .expect("add");
    let dropped = t
        .store()
        .add_screen_capture(&screen(
            t0 + ChronoDuration::seconds(1),
            "chrome.exe",
            "no keyframe kept",
            false,
        ))
        .expect("add");
    t.store().take_pending_embeddings(8).expect("take");
    t.store().set_embedding(&kept, &vec_seeded(1), &vec_info()).expect("e1");
    t.store().set_embedding(&dropped, &vec_seeded(2), &vec_info()).expect("e2");

    let mut dim512 = vec_info();
    dim512.dim = 512;
    t.store().ensure_embedding_space(&dim512).expect("512");
    assert_eq!(t.store().stats().expect("s").pending_embeddings, 0);

    t.store().ensure_embedding_space(&vec_info()).expect("768");
    assert_eq!(t.store().stats().expect("s").pending_embeddings, 1);
    let jobs = t.store().take_pending_embeddings(8).expect("take");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, kept);
    t.store().set_embedding(&kept, &vec_seeded(1), &vec_info()).expect("re-embed");
    assert_eq!(t.store().stats().expect("s").pending_embeddings, 0);
}

#[test]
fn wrong_key_for_the_store_is_reported_as_lost() {
    let _why = br_testwhy::why!("documented: opening store.db with a swapped key or missing key file reports KeyLost without silently creating a new key (agents.md 3.4)");
    let other = TempHome::new(Some("dpapi"));
    let home = TempHome::new(Some("dpapi"));

    {
        let st = SettingsStore::load(home.path());
        let vault = Arc::new(KeyVault::new(home.path(), move || st.current(), None, false));
        assert!(vault.try_load_silent().expect("load"));
        let _store = EncryptedStore::open_with_vault(home.path(), vault, None).expect("open");
    }

    {
        let st = SettingsStore::load(other.path());
        let v = KeyVault::new(other.path(), move || st.current(), None, false);
        assert!(v.try_load_silent().expect("load other"));
    }
    fs::copy(DataPaths::key_file(other.path()), DataPaths::key_file(home.path())).expect("copy key");

    {
        let st = SettingsStore::load(home.path());
        let vault = Arc::new(KeyVault::new(home.path(), move || st.current(), None, false));
        assert!(vault.try_load_silent().expect("load swapped"));
        let err = EncryptedStore::open_with_vault(home.path(), vault, None)
            .err()
            .expect("must fail");
        assert!(matches!(err, StoreError::KeyLost(_)), "expected KeyLost, got {err:?}");
    }

    fs::remove_file(DataPaths::key_file(home.path())).expect("delete key");
    {
        let st = SettingsStore::load(home.path());
        let vault = KeyVault::new(home.path(), move || st.current(), None, false);
        let err = vault.try_load_silent().expect_err("missing key");
        assert!(matches!(err, br_core::CryptoError::KeyLost(_)));
        assert!(!DataPaths::key_file(home.path()).exists());
    }
}

#[test]
fn purge_last_deletes_rows_stamped_in_the_future() {
    let _why = br_testwhy::why!("documented: purge last with span >=1 s also deletes captures stamped in the future after a clock step (agents.md 3.4)");
    let t = TempStore::new();
    let future = t
        .store()
        .add_screen_capture(&screen(Utc::now() + ChronoDuration::hours(2), "chrome.exe", "f", true))
        .expect("f");
    t.store().set_embedding(&future, &vec_seeded(9), &vec_info()).expect("e1");
    let old = t
        .store()
        .add_screen_capture(&screen(Utc::now() - ChronoDuration::hours(1), "chrome.exe", "o", true))
        .expect("o");
    t.store().set_embedding(&old, &vec_seeded(10), &vec_info()).expect("e2");

    assert_eq!(t.store().count_purge(&PurgeScope::last(ChronoDuration::minutes(5))).expect("c"), 1);
    assert_eq!(t.store().purge(&PurgeScope::last(ChronoDuration::minutes(5))).expect("p"), 1);
    assert!(t.store().get(&future).expect("g").is_none());
    assert!(t.store().get(&old).expect("g").is_some());
    assert!(
        t.store()
            .add_screen_capture(&screen(Utc::now() + ChronoDuration::seconds(1), "chrome.exe", "n", true))
            .is_ok()
    );
}

#[test]
fn panic_with_zero_minutes_still_deletes_nothing() {
    let _why = br_testwhy::why!("documented: panic with 0 minutes deletes nothing including future-stamped rows (agents.md 3.4)");
    let t = TempStore::new();
    let future = t
        .store()
        .add_screen_capture(&screen(Utc::now() + ChronoDuration::hours(2), "chrome.exe", "f", true))
        .expect("f");
    t.store().set_embedding(&future, &vec_seeded(11), &vec_info()).expect("e");
    assert_eq!(t.store().purge(&PurgeScope::last(ChronoDuration::zero())).expect("p"), 0);
    assert!(t.store().get(&future).expect("g").is_some());
}

#[test]
fn history_needles() {
    let _why = br_testwhy::why!("X1 (7ca50f3): purge history needles strip www/tld/.exe safely on multi-byte names without mid-char slicing panics");
    assert_eq!(
        EncryptedStore::history_needles(&PurgeScope::for_site("www.pornhub.com")),
        vec!["pornhub.com", "pornhub"]
    );
    assert_eq!(
        EncryptedStore::history_needles(&PurgeScope::for_site("news.bbc.co.uk")),
        vec!["news.bbc.co.uk", "bbc"]
    );
    assert_eq!(
        EncryptedStore::history_needles(&PurgeScope::for_app("chrome.exe")),
        vec!["chrome.exe", "chrome"]
    );
    assert!(EncryptedStore::history_needles(&PurgeScope::for_app("日日")).is_empty());
    assert_eq!(
        EncryptedStore::history_needles(&PurgeScope::for_app("日本語.exe")),
        vec!["日本語.exe", "日本語"]
    );
}

#[test]
fn app_and_site_purges_forget_matching_saved_searches() {
    let _why = br_testwhy::why!("documented: app and site purges remove matching entries from encrypted search_history (agents.md 3.4)");
    let t = TempStore::new();
    let now = Utc::now();
    for q in ["pornhub", "PornHub videos", "chrome tips", "weather", "acme invoice"] {
        t.store().add_history(q, now, 100).expect("add");
    }
    t.store().purge(&PurgeScope::for_site("www.pornhub.com")).expect("p");
    let mut h: Vec<String> = t.store().history(100).expect("h").into_iter().map(|x| x.q).collect();
    h.sort();
    assert_eq!(h, vec!["acme invoice", "chrome tips", "weather"]);

    t.store().purge(&PurgeScope::for_app("chrome.exe")).expect("p");
    let mut h2: Vec<String> = t.store().history(100).expect("h").into_iter().map(|x| x.q).collect();
    h2.sort();
    assert_eq!(h2, vec!["acme invoice", "weather"]);
}

#[test]
fn hybrid_search_without_text_hits_reports_the_cosine() {
    let _why = br_testwhy::why!("documented: hybrid search with no keyword hits reports raw cosine score instead of RRF 0.5 so weakMatchBelow works (agents.md 3.4)");
    let t = TempStore::new();
    let id = t
        .store()
        .add_screen_capture(&screen(
            Utc::now() - ChronoDuration::minutes(5),
            "chrome.exe",
            "Acme invoice 4471 - Gmail",
            true,
        ))
        .expect("add");
    t.store().set_embedding(&id, &vec_seeded(1), &vec_info()).expect("embed");

    let q = vec_seeded(2);
    let resp = t
        .store()
        .search(
            &SearchRequest {
                q: "zzqqxx".to_string(),
                limit: None,
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: SearchMode::Hybrid,
                site: None,
            },
            &q,
            10,
            0,
        )
        .expect("search");
    assert_eq!(resp.results.len(), 1);
    let hit = &resp.results[0];
    assert!(!hit.text_match);
    let expected = ((f64::from(hit.cosine.expect("cos").max(0.0)) * 10_000.0).round() / 10_000.0) as f32;
    assert!((hit.score - expected).abs() < 1e-4);
    assert_ne!(hit.score, 0.5f32);

    let fused = t
        .store()
        .search(
            &SearchRequest {
                q: "acme".to_string(),
                limit: None,
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: SearchMode::Hybrid,
                site: None,
            },
            &q,
            10,
            0,
        )
        .expect("fused");
    assert_eq!(fused.results.len(), 1);
    assert!(fused.results[0].text_match);
}

#[test]
fn snippet_does_not_panic_on_turkish_i_length_growth_a2() {
    let _why = br_testwhy::why!("A2 (eae89fb): snippet panicked on Turkish dotted I when lowercasing grew text past original byte offsets; offset map must clamp safely");
    let text = "İ ".repeat(150) + "zebrafinch";
    let snip = EncryptedStore::snippet(&text, &["zebrafinch".to_string()]);
    assert!(snip.contains("zebrafinch"));
    assert!(snip.chars().count() <= 300);

    let snip_arith = EncryptedStore::snippet(&("İ ".repeat(150) + "zebrafinch"), &["zebrafinch".into()]);
    assert!(snip_arith.contains("zebrafinch"));
}

#[test]
fn snippet_centres_on_greek_final_sigma_e4() {
    let _why = br_testwhy::why!("E4 (175c6aa): Greek uppercase sigma snippets were off-centre due to final sigma lowercasing; must fold per-char and map final sigma");
    let text = format!("{} ΟΔΟΣ {}", "x".repeat(400), "y".repeat(400));

    let snip_upper = EncryptedStore::snippet(&text, &["ΟΔΟΣ".to_string()]);
    assert!(
        snip_upper.starts_with('…') && snip_upper.contains("ΟΔΟΣ"),
        "expected snippet centred on ΟΔΟΣ, got: {snip_upper}"
    );

    let snip_lower = EncryptedStore::snippet(&text, &["οδος".to_string()]);
    assert!(
        snip_lower.starts_with('…') && snip_lower.contains("ΟΔΟΣ"),
        "expected snippet centred on ΟΔΟΣ for lowercase query, got: {snip_lower}"
    );
}

#[test]
fn clear_audit_query_hashes_checkpoints_wal_s3_5() {
    let _why = br_testwhy::why!("S3-5 (13f64ff): cleared audit query hashes lingered in store.db-wal; clear_audit_query_hashes must checkpoint and truncate WAL");
    let t = TempStore::new();
    let hash = "abc123deadbeef".to_string();
    t.store()
        .append_audit(&AuditEntry {
            ts: Utc::now(),
            pipe: "ui".to_string(),
            client_pid: 1,
            client_image: "ui.exe".to_string(),
            verb: "search".to_string(),
            result_count: 1,
            query_sha256: hash.clone(),
        })
        .expect("append audit");
    t.store().checkpoint().expect("initial checkpoint");

    let cleared = t
        .store()
        .clear_audit_query_hashes(&[hash])
        .expect("clear audit hashes");
    assert_eq!(1, cleared);

    let wal = {
        let mut s = DataPaths::store_db(t.home.path()).into_os_string();
        s.push("-wal");
        std::path::PathBuf::from(s)
    };
    let wal_len = fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    assert_eq!(
        0, wal_len,
        "clear_audit_query_hashes must checkpoint and truncate the WAL"
    );
    let rows = t.store().read_audit(10).expect("read audit");
    assert_eq!(1, rows.len());
    assert!(rows[0].query_sha256.is_empty());
}

#[test]
fn purge_clears_vector_index_and_raises_notice_on_keyframe_db_failure_s3_6() {
    let _why = br_testwhy::why!("S3-6 (13f64ff): purge returning Err on corrupt keyframe DB left vectors in RAM and skipped PurgeNotice; both must run right after store.db commit");
    use std::sync::Mutex;
    use br_contracts::PurgeNotice;

    let mut t = TempStore::new();
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    let ts = Utc::now() - ChronoDuration::hours(2);
    let v = vec_seeded(42);
    let id = add_ready(t.store(), ts, "secret page", &v, "chrome.exe", true);
    let month = ts.format("%Y-%m").to_string();
    let kf_path = DataPaths::keyframes_dir(t.home.path()).join(format!("{month}.db"));
    assert!(kf_path.exists());

    t.close();
    let other: Vec<u8> = (0..8192u32).map(|i| (i * 31 % 251) as u8).collect();
    fs::write(&kf_path, other).expect("month db that cannot be judged");
    t.reopen();

    assert_eq!(
        1,
        find(t.store(), "", &v, SearchMode::Vector, 10, 0)
            .results
            .len()
    );

    let notices: Arc<Mutex<Vec<PurgeNotice>>> = Arc::new(Mutex::new(Vec::new()));
    let n_cb = notices.clone();
    t.store().on_purged(move |n| n_cb.lock().unwrap().push(n.clone()));

    let res = t.store().purge(&PurgeScope::for_app("chrome.exe"));
    assert!(res.is_err(), "a month DB that cannot be opened must cause purge to return Err");

    assert!(t.store().get(&id).expect("get").is_none());
    assert!(
        find(t.store(), "", &v, SearchMode::Vector, 10, 0)
            .results
            .is_empty(),
        "deleted row must be removed from BinaryVectorIndex even if keyframe DB delete fails"
    );

    let got = notices.lock().unwrap().clone();
    assert_eq!(1, got.len());
    assert_eq!(vec![id.clone()], got[0].ids);

    let audio_id = t
        .store()
        .add_audio_capture(&audio(Utc::now() - ChronoDuration::minutes(5), "hello", ""))
        .expect("add audio");
    t.store().drop_capture(&audio_id, "test").expect("drop audio");
    let got2 = notices.lock().unwrap().clone();
    assert_eq!(2, got2.len());
    assert_eq!(vec![audio_id], got2[1].ids);
}

#[test]
fn ensure_embedding_space_is_atomic_with_job_requeue_s3_7() {
    let _why = br_testwhy::why!("S3-7 (13f64ff): ensure_embedding_space updated meta.space before job requeue succeeded; space write and requeue must share one transaction");
    let t = TempStore::new();
    let old_info = vec_info();
    t.store().ensure_embedding_space(&old_info).expect("space1");
    let id = t
        .store()
        .add_screen_capture(&screen(
            Utc::now() - ChronoDuration::hours(1),
            "chrome.exe",
            "s3-7 capture",
            true,
        ))
        .expect("add");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store().settle_without_vector(&id).expect("settle");
    assert_eq!(0, t.store().stats().expect("stats").pending_embeddings);

    let aux = Connection::open(&DataPaths::store_db(t.home.path())).expect("open aux");
    aux.exec_batch("PRAGMA cipher='sqlcipher'").unwrap();
    aux.exec_batch("PRAGMA legacy=4").unwrap();
    aux.exec_batch_sensitive(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key)))
        .unwrap();
    aux.exec_batch(
        "CREATE TRIGGER fail_jobs_s3_7 BEFORE INSERT ON jobs BEGIN SELECT RAISE(ABORT, 'inject_fail'); END;",
    )
    .unwrap();

    let new_info = EmbeddingInfo {
        model_id: "new-model".to_string(),
        revision: "r2".to_string(),
        dim: 768,
        text_revision: None,
        text_only: false,
    };
    assert!(t.store().ensure_embedding_space(&new_info).is_err());
    let cur = t.store().space().expect("space still set");
    assert_eq!(
        (old_info.model_id.as_str(), old_info.revision.as_str()),
        (cur.model_id.as_str(), cur.revision.as_str()),
        "failed requeue must roll back meta.space and in-memory space"
    );

    aux.exec_batch("DROP TRIGGER fail_jobs_s3_7").unwrap();
    drop(aux);

    t.store()
        .ensure_embedding_space(&new_info)
        .expect("retry space switch");
    let cur2 = t.store().space().expect("space updated");
    assert_eq!(
        (new_info.model_id.as_str(), new_info.revision.as_str()),
        (cur2.model_id.as_str(), cur2.revision.as_str())
    );
    assert_eq!(
        1,
        t.store().stats().expect("stats").pending_embeddings,
        "retrying after rollback must queue the old-model capture for re-embedding"
    );
}

#[test]
fn exec_batch_sensitive_executes_and_rejects_interior_nul_s3_16() {
    let _why = br_testwhy::why!("S3-16 (13f64ff): SQLCipher key SQL must run via zeroizing exec_batch_sensitive and reject interior NUL bytes");
    let h = TempHome::new(None);
    let path = h.path().join("s3_16.db");
    let conn = Connection::open(&path).expect("open");
    conn.exec_batch_sensitive("CREATE TABLE t(x INT); INSERT INTO t VALUES(42);")
        .expect("exec_batch_sensitive");
    assert_eq!(Some(42), conn.query_scalar_i64("SELECT x FROM t", &[]).unwrap());
    let err = conn.exec_batch_sensitive("SELECT 1\0;").unwrap_err();
    assert!(matches!(err, br_core::SqliteError::NulByte));
}

#[test]
fn screen_snippet_folds_greek_final_sigma_s3_17() {
    let _why = br_testwhy::why!("S3-17 (13f64ff): screen_snippet did not fold Greek final sigma when matching OCR text and title; must fold final sigma");
    let text = "Αυτό είναι λόγος εδώ";
    let snip_lower = EncryptedStore::screen_snippet("Window Title", Some(text), &["λόγοσ".to_string()]);
    assert!(
        snip_lower.contains("λόγος"),
        "expected OCR text snippet for lowercase non-final sigma query, got: {snip_lower}"
    );
    let snip_upper = EncryptedStore::screen_snippet("Window Title", Some(text), &["ΛΌΓΟΣ".to_string()]);
    assert!(
        snip_upper.contains("λόγος"),
        "expected OCR text snippet for uppercase sigma query, got: {snip_upper}"
    );
    let snip_title = EncryptedStore::screen_snippet("Ελληνικός λόγος", Some("άλλο κείμενο"), &["λόγοσ".to_string()]);
    assert_eq!("Ελληνικός λόγος", snip_title);
}

#[test]
fn settle_without_vector_keeps_the_row_and_requeues_on_space_change() {
    let _why = br_testwhy::why!("M2 (90aa342): textless Lite screens were dropped; settle_without_vector keeps them visible and requeues them when switching to Full");
    let t = TempStore::new();
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    let ts = Utc::now() - ChronoDuration::minutes(5);
    let id = t
        .store()
        .add_screen_capture(&screen(ts, "photos.exe", "holiday", true))
        .expect("add");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store().settle_without_vector(&id).expect("settle");
    let rows = t
        .store()
        .timeline(ts - ChronoDuration::minutes(1), Utc::now(), 100)
        .expect("timeline");
    assert!(rows.iter().any(|r| r.id == id), "shown in the timeline");
    assert_eq!(0, t.store().stats().expect("stats").pending_embeddings);

    let full = EmbeddingInfo {
        model_id: "full".to_string(),
        revision: "r1".to_string(),
        dim: 768,
        text_revision: None,
        text_only: false,
    };
    t.store().ensure_embedding_space(&full).expect("new space");
    let jobs = t.store().take_pending_embeddings(10).expect("take");
    assert!(jobs.iter().any(|j| j.id == id), "re-queued for the image model");
}

#[test]
fn vectorless_screens_are_queued_without_a_space_change() {
    let _why = br_testwhy::why!("R1 (453cd67): screens stored without a vector in Lite were not queued after switching to Full without a space change; queue_vectorless_screens queues them");
    let t = TempStore::new();
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    let ts = Utc::now() - ChronoDuration::minutes(5);
    let bare = t
        .store()
        .add_screen_capture(&screen(ts, "photos.exe", "black", true))
        .expect("add");
    let done = t
        .store()
        .add_screen_capture(&screen(ts + ChronoDuration::seconds(5), "code.exe", "text", false))
        .expect("add");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store().settle_without_vector(&bare).expect("settle");
    t.store().set_embedding(&done, &vec_seeded(1), &vec_info()).expect("embed");

    assert_eq!(1, t.store().queue_vectorless_screens().expect("queue"));
    let jobs = t.store().take_pending_embeddings(10).expect("take");
    assert_eq!(vec![bare.clone()], jobs.iter().map(|j| j.id.clone()).collect::<Vec<_>>());
}


#[test]
fn text_read_by_the_better_model_is_not_offered_to_the_lite_one() {
    let _why = br_testwhy::why!("B4b Home said that newer models are installed on a first install; text that the full OCR model had read was offered to the smaller one that the PC uses, and only text of a worse or older model is stale");
    let t = TempStore::new();
    let ts = Utc::now() - ChronoDuration::minutes(10);
    for (i, rev) in ["rec-br.onnx@111111111111", "rec-br-lite.onnx@222222222222", "rec-br-lite.onnx@000000000000"]
        .iter()
        .enumerate()
    {
        let mut cap = screen(ts + ChronoDuration::seconds(i as i64), "notes.exe", "Draft", true);
        cap.text = Some(format!("text {i}"));
        cap.ocr_rev = Some((*rev).to_string());
        let id = t.store().add_screen_capture(&cap).expect("add");
        let _ = t.store().take_pending_embeddings(10).expect("take");
        t.store().settle_without_vector(&id).expect("settle");
    }
    let stale = |cur: &str| {
        let n = t.store().count_stale_ocr(cur).expect("count");
        assert_eq!(n as usize, t.store().stale_ocr_batch(cur, 10).expect("batch").len());
        n
    };
    assert_eq!(1, stale("rec-br-lite.onnx@222222222222"));
    assert_eq!(2, stale("rec-br.onnx@111111111111"));
}

#[test]
fn replace_capture_text_updates_text_fts_and_optional_requeue() {
    let _why = br_testwhy::why!("documented: replace_capture_text updates stored text, FTS5 index, ocr_rev, and optionally requeues embedding (agents.md 3.4, 1c31ecf)");
    let t = TempStore::new();
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    let ts = Utc::now() - ChronoDuration::minutes(10);
    let mut cap = screen(ts, "notes.exe", "Draft", true);
    cap.text = Some("alphaoldtoken in document".to_string());
    cap.ocr_rev = Some("rec_old.onnx@111111111111".to_string());
    let id = t.store().add_screen_capture(&cap).expect("add");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store()
        .set_embedding(&id, &vec_seeded(1), &vec_info())
        .expect("embed");

    assert_eq!(
        1,
        find(t.store(), "alphaoldtoken", &[], SearchMode::Text, 10, 1 << 20)
            .results
            .len()
    );
    assert_eq!(
        0,
        find(t.store(), "betanewtoken", &[], SearchMode::Text, 10, 1 << 20)
            .results
            .len()
    );

    let batch = t
        .store()
        .stale_ocr_batch("rec_new.onnx@222222222222", 10)
        .expect("batch");
    assert_eq!(1, batch.len());
    assert_eq!(id, batch[0].id);

    t.store()
        .replace_capture_text(
            batch[0].rid,
            &id,
            "betanewtoken refreshed",
            "rec_new.onnx@222222222222",
            false,
        )
        .expect("replace");
    assert_eq!(
        0,
        find(t.store(), "alphaoldtoken", &[], SearchMode::Text, 10, 1 << 20)
            .results
            .len(),
        "old word must no longer match FTS"
    );
    assert_eq!(
        1,
        find(t.store(), "betanewtoken", &[], SearchMode::Text, 10, 1 << 20)
            .results
            .len(),
        "new word must match FTS"
    );
    assert_eq!(0, t.store().stats().expect("stats").pending_embeddings);
    assert_eq!(
        0,
        t.store()
            .count_stale_ocr("rec_new.onnx@222222222222")
            .expect("count")
    );
    assert_eq!(
        "betanewtoken refreshed".to_string(),
        t.store().get(&id).expect("get").expect("row").text
    );

    t.store()
        .replace_capture_text(
            batch[0].rid,
            &id,
            "gammathirdtoken",
            "rec_v3.onnx@333333333333",
            true,
        )
        .expect("replace requeue");
    assert_eq!(1, t.store().stats().expect("stats").pending_embeddings);
    assert_eq!(
        1,
        find(t.store(), "gammathirdtoken", &[], SearchMode::Text, 10, 1 << 20)
            .results
            .len()
    );
}

#[test]
fn stale_ocr_count_batch_and_mark_ocr_rev() {
    let _why = br_testwhy::why!("344fc44: captures with failed OCR kept NULL ocr_rev and triggered bogus re-OCR offers; screens whose read failed for good with this model must be excluded from stale OCR count and batch");
    let t = TempStore::new();
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    let t0 = Utc::now() - ChronoDuration::minutes(30);

    let mut c1 = screen(t0, "app1.exe", "Title 1", true);
    c1.ocr_rev = None;
    let id1 = t.store().add_screen_capture(&c1).expect("c1");

    let mut c2 = screen(t0 + ChronoDuration::seconds(10), "app2.exe", "Title 2", true);
    c2.ocr_rev = Some("old@aaaaaaaaaaaa".to_string());
    let id2 = t.store().add_screen_capture(&c2).expect("c2");

    let mut c3 = screen(t0 + ChronoDuration::seconds(20), "app3.exe", "Title 3", true);
    c3.ocr_rev = Some("cur@bbbbbbbbbbbb".to_string());
    let id3 = t.store().add_screen_capture(&c3).expect("c3");

    let c4 = screen(t0 + ChronoDuration::seconds(30), "app4.exe", "Title 4", false);
    let id4 = t.store().add_screen_capture(&c4).expect("c4");

    let mut c5 = screen(t0 + ChronoDuration::seconds(40), "app5.exe", "Title 5", true);
    c5.ocr_rev = Some(br_contracts::ocr_models::unread_failed_rev("cur@bbbbbbbbbbbb"));
    let id5 = t.store().add_screen_capture(&c5).expect("c5");

    let _ = t.store().take_pending_embeddings(10).expect("take");
    for (i, id) in [&id1, &id2, &id3, &id4, &id5].iter().enumerate() {
        t.store()
            .set_embedding(id, &vec_seeded(i as i32 + 1), &vec_info())
            .expect("embed");
    }

    assert_eq!(2, t.store().count_stale_ocr("cur@bbbbbbbbbbbb").expect("count"));
    let batch = t
        .store()
        .stale_ocr_batch("cur@bbbbbbbbbbbb", 10)
        .expect("batch");
    assert_eq!(2, batch.len());
    assert_eq!(id1, batch[0].id);
    assert_eq!(id2, batch[1].id);
    assert!(batch[0].rid < batch[1].rid);

    t.store()
        .mark_ocr_rev(batch[0].rid, &id1, "cur@bbbbbbbbbbbb")
        .expect("mark");
    assert_eq!(1, t.store().count_stale_ocr("cur@bbbbbbbbbbbb").expect("count2"));
    let batch2 = t
        .store()
        .stale_ocr_batch("cur@bbbbbbbbbbbb", 10)
        .expect("batch2");
    assert_eq!(vec![id2], batch2.into_iter().map(|r| r.id).collect::<Vec<_>>());
}

#[test]
fn a_re_read_never_writes_to_the_capture_that_took_a_purged_rid() {
    let _why = br_testwhy::why!("s20 F11: SQLite reuses the highest deleted rid, so a re-read wrote the text of a purged screen to a new capture; both writes check the id too");
    let t = TempStore::new();
    let cur = "cur@bbbbbbbbbbbb";
    let ts = Utc::now() - ChronoDuration::minutes(5);
    let old_id = t
        .store()
        .add_screen_capture(&screen(ts, "bank.exe", "Bank", true))
        .expect("old");
    t.store().settle_without_vector(&old_id).expect("settle");
    let old = t.store().stale_ocr_batch(cur, 10).expect("batch").remove(0);
    t.store()
        .purge(&PurgeScope::for_id(old_id))
        .expect("purge");

    let mut cap = screen(ts + ChronoDuration::seconds(30), "notes.exe", "Notes", true);
    cap.text = Some("mynotestoken".to_string());
    let new_id = t.store().add_screen_capture(&cap).expect("new");
    t.store().settle_without_vector(&new_id).expect("settle");
    let new = t.store().stale_ocr_batch(cur, 10).expect("batch").remove(0);
    assert_eq!(old.rid, new.rid, "the rid is reused");

    t.store()
        .replace_capture_text(old.rid, &old.id, "purgedsecrettoken", cur, false)
        .expect("replace");
    t.store().mark_ocr_rev(old.rid, &old.id, cur).expect("mark");
    assert_eq!("mynotestoken", t.store().get(&new.id).expect("get").expect("row").text);
    assert!(
        find(t.store(), "purgedsecrettoken", &[], SearchMode::Text, 10, 1 << 20)
            .results
            .is_empty()
    );
    assert_eq!(1, t.store().count_stale_ocr(cur).expect("count"));
}

#[test]
fn ensure_embedding_space_new_revision_defers_old_space_but_queues_vectorless() {
    let _why = br_testwhy::why!("documented: new embedding revision defers old vectors to opt-in reindex while immediately queueing vectorless screens (agents.md 3.4, 1c31ecf)");
    let t = TempStore::new();
    t.store().ensure_embedding_space(&vec_info()).expect("first space");
    assert_eq!(0, t.store().stats().expect("stats").pending_embeddings);
    assert_eq!(0, t.store().count_stale_vectors().expect("stale"));

    let t0 = Utc::now() - ChronoDuration::minutes(20);
    let embedded = add_ready(t.store(), t0, "embedded", &vec_seeded(5), "code.exe", true);
    let bare = t
        .store()
        .add_screen_capture(&screen(
            t0 + ChronoDuration::seconds(5),
            "photos.exe",
            "bare",
            true,
        ))
        .expect("bare");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store().settle_without_vector(&bare).expect("settle");
    assert_eq!(0, t.store().stats().expect("stats").pending_embeddings);

    let next_rev = EmbeddingInfo {
        model_id: vec_info().model_id,
        revision: "rev-2".to_string(),
        dim: 768,
        text_revision: None,
        text_only: false,
    };
    t.store()
        .ensure_embedding_space(&next_rev)
        .expect("new revision");

    let jobs = t.store().take_pending_embeddings(10).expect("take");
    assert_eq!(vec![bare], jobs.iter().map(|j| j.id.clone()).collect::<Vec<_>>());
    assert_eq!(1, t.store().count_stale_vectors().expect("stale count"));

    let queued = t.store().queue_stale_vectors().expect("queue stale");
    assert!(queued >= 1);
    let jobs2 = t.store().take_pending_embeddings(10).expect("take2");
    assert!(jobs2.iter().any(|j| j.id == embedded));
}

#[test]
fn reembed_text_revision_equal_requeues_only_image_rows_and_keeps_them_searchable() {
    let _why = br_testwhy::why!("documented: model upgrade sharing text_revision keeps text/audio vectors and only queues image rows while keeping old vectors searchable (agents.md 3.4, c629c26)");
    let t = TempStore::new();
    let old_space = EmbeddingInfo {
        model_id: "google/embeddinggemma-2".to_string(),
        revision: "f9972ac22e696a105c482202646979e33e4b5a1e".to_string(),
        dim: 768,
        text_revision: None,
        text_only: false,
    };
    t.store()
        .ensure_embedding_space(&old_space)
        .expect("old space");

    let t0 = Utc::now() - ChronoDuration::minutes(20);
    let img_vec = vec_seeded(11);
    let img_id = t
        .store()
        .add_screen_capture(&screen(t0, "code.exe", "editor screen", true))
        .expect("screen");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store()
        .set_embedding(&img_id, &img_vec, &old_space)
        .expect("set img");

    let txt_vec = vec_seeded(22);
    let audio_id = t
        .store()
        .add_audio_capture(&audio(t0 + ChronoDuration::seconds(5), "quarterly budget", "teams.exe"))
        .expect("audio");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store()
        .set_embedding(&audio_id, &txt_vec, &old_space)
        .expect("set audio");

    let new_space = EmbeddingInfo {
        model_id: "Celarvel/BetterRecall-Embedding-1.0".to_string(),
        revision: "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3".to_string(),
        dim: 768,
        text_revision: Some("f9972ac22e696a105c482202646979e33e4b5a1e".to_string()),
        text_only: false,
    };
    t.store()
        .ensure_embedding_space(&new_space)
        .expect("new space");

    assert_eq!(1, t.store().count_stale_vectors().expect("stale"));

    let hits = find(t.store(), "unrelated", &img_vec, SearchMode::Vector, 50, 1 << 20);
    assert!(
        hits.results.iter().any(|h| h.id == img_id),
        "old image vector must stay searchable until replaced"
    );

    let queued = t.store().queue_stale_vectors().expect("queue stale");
    assert_eq!(1, queued);
    let jobs = t.store().take_pending_embeddings(10).expect("take");
    assert_eq!(vec![img_id], jobs.iter().map(|j| j.id.clone()).collect::<Vec<_>>());
}

#[test]
fn reembed_text_revision_different_requeues_all_rows() {
    let _why = br_testwhy::why!("documented: model upgrade with a different text_revision marks both screen and audio vectors stale for opt-in reindex (agents.md 3.4, c629c26)");
    let t = TempStore::new();
    let old_space = EmbeddingInfo {
        model_id: "google/embeddinggemma-2".to_string(),
        revision: "old-rev".to_string(),
        dim: 768,
        text_revision: None,
        text_only: false,
    };
    t.store().ensure_embedding_space(&old_space).expect("old");

    let t0 = Utc::now() - ChronoDuration::minutes(20);
    let img_id = t
        .store()
        .add_screen_capture(&screen(t0, "code.exe", "screen", true))
        .expect("screen");
    let audio_id = t
        .store()
        .add_audio_capture(&audio(t0 + ChronoDuration::seconds(5), "spoken text", "teams.exe"))
        .expect("audio");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store()
        .set_embedding(&img_id, &vec_seeded(1), &old_space)
        .expect("set img");
    t.store()
        .set_embedding(&audio_id, &vec_seeded(2), &old_space)
        .expect("set audio");

    let new_space = EmbeddingInfo {
        model_id: "other/model".to_string(),
        revision: "new-rev".to_string(),
        dim: 768,
        text_revision: Some("different-text-rev".to_string()),
        text_only: false,
    };
    t.store().ensure_embedding_space(&new_space).expect("new");

    assert_eq!(2, t.store().count_stale_vectors().expect("stale"));
    let queued = t.store().queue_stale_vectors().expect("queue");
    assert_eq!(2, queued);
}

#[test]
fn reembed_lite_text_only_with_matching_text_revision_requeues_nothing() {
    let _why = br_testwhy::why!("documented: text-only Lite upgrade sharing text_revision marks zero rows stale and queues nothing (agents.md 3.4, c629c26)");
    let t = TempStore::new();
    let old_space = EmbeddingInfo {
        model_id: "google/embeddinggemma-2".to_string(),
        revision: "f9972ac22e696a105c482202646979e33e4b5a1e".to_string(),
        dim: 768,
        text_revision: None,
        text_only: true,
    };
    t.store().ensure_embedding_space(&old_space).expect("old");

    let t0 = Utc::now() - ChronoDuration::minutes(20);
    let scr_id = t
        .store()
        .add_screen_capture(&screen(t0, "code.exe", "screen in lite", true))
        .expect("screen");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store()
        .set_embedding(&scr_id, &vec_seeded(7), &old_space)
        .expect("set");

    let lite_new = EmbeddingInfo {
        model_id: "Celarvel/BetterRecall-Embedding-1.0".to_string(),
        revision: "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3".to_string(),
        dim: 768,
        text_revision: Some("f9972ac22e696a105c482202646979e33e4b5a1e".to_string()),
        text_only: true,
    };
    t.store().ensure_embedding_space(&lite_new).expect("lite");

    assert_eq!(0, t.store().count_stale_vectors().expect("stale"));
    assert_eq!(0, t.store().queue_stale_vectors().expect("queue"));
}

#[test]
fn get_info_returns_stored_fields_and_hides_pending_rows() {
    let _why = br_testwhy::why!("documented: UI-only get_info returns stored capture facts for viewer and hides pending unembedded rows (agents.md 3.4, 648bed5)");
    let t = TempStore::new();
    let mut c = screen(Utc::now(), "app", "info test", true);
    c.exe_path = r"C:\Users\x\app.exe".to_string();
    c.monitor = 1;
    c.change = Some(12.5);
    c.switch = true;
    let id = t.store().add_screen_capture(&c).unwrap();
    assert_eq!(None, t.store().get_info(&id).unwrap());
    let _ = t.store().take_pending_embeddings(10).unwrap();
    t.store().set_embedding(&id, &vec_seeded(3), &vec_info()).unwrap();
    let info = t.store().get_info(&id).unwrap().expect("ready row has info");
    assert_eq!(id, info.id);
    assert_eq!("app.exe", info.exe);
    assert_eq!((1, 1280, 720), (info.monitor, info.width, info.height));
    assert_eq!(Some(12.5), info.change_pct);
    assert!(info.is_switch);
    assert_eq!(None, info.ocr_rev);
    assert_eq!(None, t.store().get_info("s_missing").unwrap());
}

#[test]
fn take_pending_new_only_skips_captures_with_vectors() {
    let _why = br_testwhy::why!("S2 (4360965): fake inference overwrote real vectors during re-embed backlog; take_new_embeddings must take only state-0 captures");
    let t = TempStore::new();
    let now = Utc::now();
    let old = t
        .store()
        .add_screen_capture(&screen(now - ChronoDuration::minutes(5), "notepad.exe", "old", true))
        .expect("add old");
    t.store().set_embedding(&old, &vec_seeded(1), &vec_info()).expect("embed old");
    let mut other = vec_info();
    other.model_id = "other/model".to_string();
    t.store().ensure_embedding_space(&other).expect("space");
    t.store().queue_stale_vectors().expect("queue stale");
    let fresh = t
        .store()
        .add_screen_capture(&screen(now, "notepad.exe", "new", true))
        .expect("add new");
    let jobs = t.store().take_new_embeddings(10).expect("take new");
    let ids: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(vec![fresh.as_str()], ids);
}

#[test]
fn same_id_revision_with_head_keeps_vectors() {
    let _why = br_testwhy::why!("documented: Embedding 1.1 head update keeping same model_id and revision leaves existing vectors valid without re-embed (agents.md 3.4, 8b84d4f)");
    let t = TempStore::new();
    let v10 = EmbeddingInfo {
        model_id: br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0.to_string(),
        revision: "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3".to_string(),
        dim: 768,
        text_revision: Some("f9972ac22e696a105c482202646979e33e4b5a1e".to_string()),
        text_only: false,
    };
    t.store().ensure_embedding_space(&v10).expect("1.0");
    let t0 = Utc::now() - ChronoDuration::minutes(10);
    let id = t
        .store()
        .add_screen_capture(&screen(t0, "app.exe", "hello", true))
        .expect("screen");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store()
        .set_embedding(&id, &vec_seeded(1), &v10)
        .expect("set");

    let v11 = EmbeddingInfo {
        model_id: br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0.to_string(),
        revision: "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3".to_string(),
        dim: 768,
        text_revision: Some("f9972ac22e696a105c482202646979e33e4b5a1e".to_string()),
        text_only: false,
    };
    t.store().ensure_embedding_space(&v11).expect("1.1");
    assert_eq!(0, t.store().count_stale_vectors().expect("stale"));
    assert_eq!(0, t.store().queue_stale_vectors().expect("queue"));
}

#[test]
fn switch_to_siglip_marks_all_stale() {
    let _why = br_testwhy::why!("documented: switching embeddingModel to siglip2 estimates switch count and marks all existing vectors stale (agents.md 3.4, 1a19709)");
    let t = TempStore::new();
    let betterrecall = EmbeddingInfo {
        model_id: br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0.to_string(),
        revision: "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3".to_string(),
        dim: 768,
        text_revision: Some("f9972ac22e696a105c482202646979e33e4b5a1e".to_string()),
        text_only: false,
    };
    t.store().ensure_embedding_space(&betterrecall).expect("br");
    let t0 = Utc::now() - ChronoDuration::minutes(10);
    let id = t
        .store()
        .add_screen_capture(&screen(t0, "app.exe", "hello", true))
        .expect("screen");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store()
        .set_embedding(&id, &vec_seeded(2), &betterrecall)
        .expect("set");
    assert_eq!((1, 0), t.store().count_switch_captures(true).expect("est siglip"));
    assert_eq!((0, 0), t.store().count_switch_captures(false).expect("est text"));

    let siglip = EmbeddingInfo {
        model_id: "google/siglip2-base-patch16-224".to_string(),
        revision: "siglip-r1".to_string(),
        dim: 768,
        text_revision: None,
        text_only: false,
    };
    t.store().ensure_embedding_space(&siglip).expect("siglip");
    assert_eq!(1, t.store().count_stale_vectors().expect("stale"));
    assert_eq!(1, t.store().queue_stale_vectors().expect("queue"));
}

#[test]
fn switch_to_text_keeps_vectors() {
    let _why = br_testwhy::why!("documented: switching from BetterRecall full to text-only with matching text_revision keeps existing vectors valid (agents.md 3.4, 1a19709)");
    let t = TempStore::new();
    let betterrecall = EmbeddingInfo {
        model_id: br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0.to_string(),
        revision: "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3".to_string(),
        dim: 768,
        text_revision: Some("f9972ac22e696a105c482202646979e33e4b5a1e".to_string()),
        text_only: false,
    };
    t.store().ensure_embedding_space(&betterrecall).expect("br");
    let t0 = Utc::now() - ChronoDuration::minutes(10);
    let id = t
        .store()
        .add_screen_capture(&screen(t0, "app.exe", "hello", true))
        .expect("screen");
    let _ = t.store().take_pending_embeddings(10).expect("take");
    t.store()
        .set_embedding(&id, &vec_seeded(3), &betterrecall)
        .expect("set");

    let text_mode = EmbeddingInfo {
        model_id: br_contracts::embedding_models::MODEL_ID_BETTERRECALL_1_0.to_string(),
        revision: "lite-r1".to_string(),
        dim: 768,
        text_revision: Some("f9972ac22e696a105c482202646979e33e4b5a1e".to_string()),
        text_only: true,
    };
    t.store().ensure_embedding_space(&text_mode).expect("text");
    assert_eq!(0, t.store().count_stale_vectors().expect("stale"));
    assert_eq!(0, t.store().queue_stale_vectors().expect("queue"));
}

#[test]
fn small_screen_changes_count_as_near_duplicates() {
    let _why = br_testwhy::why!("documented: near-duplicate skipping while behind drops non-switch screens below NEAR_DUP_MAX_CHANGE but never drops switches, first frames, or audio (de2aed1)");
    use br_core::store::encrypted_store::{NEAR_DUP_MAX_CHANGE, is_near_duplicate};
    assert!(is_near_duplicate(0, Some(3.0), Some(0)));
    assert!(is_near_duplicate(0, Some(NEAR_DUP_MAX_CHANGE - 0.1), None));
    assert!(!is_near_duplicate(0, Some(NEAR_DUP_MAX_CHANGE), Some(0)), "a bigger change is indexed");
    assert!(!is_near_duplicate(0, Some(3.0), Some(1)), "an app or window switch is indexed");
    assert!(!is_near_duplicate(0, None, None), "the first frame of a monitor is indexed");
    assert!(!is_near_duplicate(1, Some(3.0), Some(0)), "audio is never a near-duplicate");
}

#[test]
fn the_snippet_finds_words_without_their_accents() {
    let _why = br_testwhy::why!("sweep21 C8: the text index ignores accents but the snippet did not, so a search typed without accents showed only the window title; both compare the plain letters");
    let long = format!("{} Cuộc họp ở Đà Nẵng, café naïve", "x ".repeat(300));
    for q in ["hop", "da", "nang", "cafe", "naïve", "naive", "họp"] {
        let tokens = EncryptedStore::tokens(q);
        let s = EncryptedStore::screen_snippet("Mail", Some(&long), &tokens);
        assert!(s.contains("Đà Nẵng"), "{q}: {s}");
    }
    let nfd = format!("{} cafe\u{301} au lait", "x ".repeat(300));
    assert!(EncryptedStore::screen_snippet("Mail", Some(&nfd), &EncryptedStore::tokens("café")).contains("au lait"));
    let korean = format!("{} 횐 end", "x ".repeat(300));
    assert_eq!("Mail", EncryptedStore::screen_snippet("Mail", Some(&korean), &EncryptedStore::tokens("회")));
}

#[test]
fn neighbors_of_the_same_millisecond_have_an_order() {
    let _why = br_testwhy::why!("sweep21 C10: two captures of the same millisecond each named the other as the one before, so a client stepping back went in a circle; the row number decides");
    let t = TempStore::new();
    let now = Utc::now();
    let a = add_ready(t.store(), now, "A", &vec_seeded(1), "a.exe", true);
    let b = add_ready(t.store(), now, "B", &vec_seeded(2), "a.exe", true);
    let c = add_ready(t.store(), now + ChronoDuration::seconds(1), "C", &vec_seeded(3), "a.exe", true);
    let around = |id: &str| {
        let (x, y) = t.store().neighbors(id, 5).unwrap().unwrap();
        let ids = |v: Vec<br_contracts::CaptureMeta>| v.into_iter().map(|m| m.id).collect::<Vec<_>>();
        (ids(x), ids(y))
    };
    assert_eq!((vec![], vec![b.clone(), c.clone()]), around(&a));
    assert_eq!((vec![a.clone()], vec![c.clone()]), around(&b));
    assert_eq!((vec![b, a], vec![]), around(&c));
}

#[test]
fn filtered_text_search_looks_at_every_match_and_ties_are_newest_first() {
    let _why = br_testwhy::why!("sweep21 C2: filters ran after the best 4000 matches were picked and equal ranks came oldest first, so a common word with a time, app, site or kind filter found nothing; the filters are part of the text query and equal ranks are newest first");
    let t = TempStore::new();
    let now = Utc::now();
    let c = Connection::open(&DataPaths::store_db(t.home.path())).unwrap();
    c.exec_batch("PRAGMA cipher='sqlcipher'; PRAGMA legacy=4;").unwrap();
    c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", hex_upper(&t.key))).unwrap();
    let first = (now - ChronoDuration::days(20)).timestamp_millis();
    c.exec_batch(&format!(
        "BEGIN; WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM s WHERE i<5999)
         INSERT INTO captures(id,ts,kind,app,app_lc,exe,title,text,monitor,width,height,dhash,duration_ms,state,has_keyframe,keep_keyframe,kf_month,site)
         SELECT 's_'||i, {first}+i*60000, 0, 'Editor', 'editor', '', 'Doc', 'quarterly report', 0,1,1,0,0,1,0,0,NULL,'' FROM s;
         INSERT INTO fts(rowid,title,app,text) SELECT rid,title,app,text FROM captures; COMMIT;"
    ))
    .unwrap();
    drop(c);
    let mut shot = screen(now - ChronoDuration::minutes(3), "Mail", "Doc", true);
    shot.text = Some("quarterly report".to_string());
    shot.site = "example.com".to_string();
    let shot = t.store().add_screen_capture(&shot).unwrap();
    t.store().settle_without_vector(&shot).unwrap();
    let sound = t
        .store()
        .add_audio_capture(&audio(now - ChronoDuration::minutes(2), "the long quarterly report was read out aloud today", "Meet"))
        .unwrap();

    let find = |f: &dyn Fn(&mut SearchRequest)| {
        let mut r = SearchRequest {
            q: "report".to_string(), limit: Some(50), offset: None, from: None, to: None, app: None, kind: None, mode: SearchMode::Text, site: None,
        };
        f(&mut r);
        t.store().search(&r, &[], 50, 1 << 20).unwrap().results.into_iter().map(|h| h.id).collect::<Vec<_>>()
    };
    let both = [shot.clone(), sound.clone()];
    assert_eq!(both.to_vec(), find(&|r| r.from = Some(now - ChronoDuration::hours(1))));
    assert_eq!(vec![shot.clone()], find(&|r| r.app = Some("Mail".to_string())));
    assert_eq!(vec![shot.clone()], find(&|r| r.site = Some("www.example.com".to_string())));
    assert_eq!(vec![sound.clone()], find(&|r| r.kind = Some(vec![CaptureKind::Audio])));
    assert_eq!(both.to_vec(), find(&|r| {
        r.kind = Some(vec![CaptureKind::Audio, CaptureKind::Screen]);
        r.from = Some(now - ChronoDuration::hours(1));
    }));
    assert_eq!(vec![shot.clone()], find(&|r| {
        r.kind = Some(vec![CaptureKind::Screen]);
        r.from = Some(now - ChronoDuration::hours(1));
    }));
    assert!(find(&|r| r.kind = Some(vec![CaptureKind::Replay])).is_empty());
    assert!(find(&|r| {
        r.app = Some("Mail".to_string());
        r.to = Some(now - ChronoDuration::hours(1));
    }).is_empty());
    let plain = find(&|_| {});
    assert_eq!((shot, "s_5999", "s_5998"), (plain[0].clone(), plain[1].as_str(), plain[2].as_str()));
}

#[test]
fn a_page_that_shares_only_stop_words_is_no_text_match_f11() {
    let _why = br_testwhy::why!("F11: 'travel to Kyoto temple' put a page that has only 'to' above the Kyoto page with score 0.99; a word counts by how rare it is in the index and by its length, in every language, and a query of only common words still finds");
    let t = TempStore::new();
    let t0 = Utc::now() - ChronoDuration::hours(2);
    let q = vec_seeded(7);
    let at = |m: i64| t0 + ChronoDuration::minutes(m);
    let rain = add_ready(t.store(), at(0), "H\u{f4}m nay tr\u{1edd}i m\u{1b0}a to \u{1edf} H\u{e0} N\u{1ed9}i", &vec_near(&vec_near(&q, 3), 9), "winword.exe", true);
    let kyoto = add_ready(t.store(), at(1), "\u{4eac}\u{90fd}\u{306e}\u{304a}\u{5bfa}", &q, "notepad.exe", true);
    let disk = add_ready(t.store(), at(2), "The backup job of the server failed", &vec_seeded(40), "wt.exe", true);
    for i in 0..5 {
        add_ready(t.store(), at(3 + i), &format!("The list of the day {i}"), &vec_seeded(1000 + i as i32), "a.exe", true);
    }
    let hybrid = |text: &str| find(t.store(), text, &q, SearchMode::Hybrid, 50, 1 << 20).results;

    for text in ["travel to Kyoto temple", "outage of the storage"] {
        let r = hybrid(text);
        assert_eq!(kyoto, r[0].id, "{text}");
        assert!(r.iter().all(|h| !h.text_match), "{text}");
        assert_eq!(8, r.len(), "{text}: nothing is lost");
    }
    let r = hybrid("backup of the photos");
    assert!(r.iter().find(|h| h.id == disk).unwrap().text_match, "one real word is a match");
    assert_eq!(1, r.iter().filter(|h| h.text_match).count());
    let r = hybrid("to");
    assert!(r[0].id == rain && r[0].text_match, "a query of one common word");
    let r = hybrid("of the");
    assert_eq!(6, r.iter().filter(|h| h.text_match).count(), "a query of only common words");
    let r = find(t.store(), "travel to Kyoto temple", &q, SearchMode::Text, 50, 1 << 20).results;
    assert_eq!(vec![rain], r.iter().map(|h| h.id.clone()).collect::<Vec<_>>(), "text search alone is unchanged");
}

#[test]
fn a_delete_by_the_user_removes_saved_rule_variables_d1() {
    let _why = br_testwhy::why!("D-1: Recall Gate variables can hold captured text and stayed in the database after a delete, also with Recall Gate off; every delete by the user removes them in the same step, retention does not");
    let t = TempStore::new();
    let now = Utc::now();
    let id = add_ready(t.store(), now - ChronoDuration::hours(1), "Acme invoice", &vec_seeded(1), "chrome.exe", true);
    let key = br_core::GATE_VARS_META_KEY;
    let put = || t.store().set_meta(key, Some("{\"last\":\"Acme invoice\"}")).unwrap();
    let kept = || t.store().get_meta(key).unwrap().is_some();
    put();
    t.store().run_maintenance(&Settings::default(), true).unwrap();
    assert!(kept(), "retention keeps them");
    t.store().purge(&PurgeScope::for_id("s_none")).unwrap();
    assert!(kept(), "nothing was deleted");
    t.store().purge(&PurgeScope::for_id(&id)).unwrap();
    assert!(!kept(), "one capture");
    for scope in [PurgeScope::last(ChronoDuration::minutes(5)), PurgeScope::for_app("none.exe"), PurgeScope::for_site("none.example")] {
        put();
        t.store().purge(&scope).unwrap();
        assert!(!kept(), "{}", scope.kind);
    }
}

#[test]
fn screens_that_were_never_read_are_offered_until_they_fail_for_good_g5() {
    let _why = br_testwhy::why!("0.7.1 G5: screens saved while text recognition was missing were left out of Update older captures, so secrets stayed readable in them for ever; they are offered until a read fails for good with that model");
    let t = TempStore::new();
    let mut cap = screen(Utc::now() - ChronoDuration::minutes(5), "bank.exe", "Bank", true);
    cap.ocr_rev = Some(br_contracts::ocr_models::UNREAD_OCR_REV.to_string());
    let id = t.store().add_screen_capture(&cap).expect("add");
    t.store().settle_without_vector(&id).expect("settle");
    let (medium, lite) = ("rec-br.onnx@111111111111", "rec-br-lite.onnx@222222222222");
    let count = |cur: &str| t.store().count_stale_ocr(cur).expect("count");
    assert_eq!((1, 1), (count(medium), count(lite)));
    let row = t.store().stale_ocr_batch(medium, 10).expect("batch").remove(0);
    assert!(row.unread);

    let failed = br_contracts::ocr_models::unread_failed_rev(lite);
    t.store().mark_ocr_rev(row.rid, &id, &failed).expect("mark");
    assert_eq!((1, 0), (count(medium), count(lite)), "a better model may try again");
    assert!(t.store().stale_ocr_batch(medium, 10).expect("batch")[0].unread);

    let failed = br_contracts::ocr_models::unread_failed_rev(medium);
    t.store().mark_ocr_rev(row.rid, &id, &failed).expect("mark");
    assert_eq!((0, 0), (count(medium), count(lite)));
}

#[test]
fn screens_saved_without_text_and_mark_count_as_never_read_g5() {
    let _why = br_testwhy::why!("0.7.1 G5-1, decision D-14: a screen saved with text recognition off, or by 0.4.5 and older without its model, has no mark; the update read only its text and left the secrets in the picture. One that has text was redacted when it was saved and stays as it is");
    let t = TempStore::new();
    let cur = "rec-br.onnx@111111111111";
    let add = |minutes: i64, text: Option<&str>| {
        let mut cap = screen(Utc::now() - ChronoDuration::minutes(minutes), "bank.exe", "Bank", true);
        cap.ocr_rev = None;
        cap.text = text.map(str::to_string);
        let id = t.store().add_screen_capture(&cap).expect("add");
        t.store().settle_without_vector(&id).expect("settle");
        id
    };
    let (bare, read) = (add(5, None), add(4, Some("Balance")));
    let rows = t.store().stale_ocr_batch(cur, 10).expect("batch");
    let unread = |id: &str| rows.iter().find(|r| r.id == id).expect("offered").unread;
    assert_eq!((true, false), (unread(&bare), unread(&read)));

    let picture = RedactedPicture { mime: "image/webp", bytes: b"redacted", width: 8, height: 8 };
    let redact = |id: &str| {
        let row = rows.iter().find(|r| r.id == id).expect("row");
        t.store().redact_unread_capture(row.rid, id, "Bank", Some(&picture)).expect("redact")
    };
    assert_eq!((true, false), (redact(&bare), redact(&read)));
}

#[test]
fn day_counts_match_what_the_timeline_lists() {
    let _why = br_testwhy::why!("0.8.0 calendar rings: each day counts exactly the captures the Timeline lists for it, with day borders that are not UTC midnight");
    let t = TempStore::new();
    let start = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00+05:30").unwrap().with_timezone(&Utc);
    let starts: Vec<_> = (0..4).map(|d| start + ChronoDuration::days(d)).collect();
    let ms = ChronoDuration::milliseconds(1);
    for (i, ts) in [start - ms, start, starts[1] - ms, starts[1], starts[1] + ChronoDuration::minutes(7), starts[3]].into_iter().enumerate() {
        let id = t.store().add_screen_capture(&screen(ts, "a.exe", &format!("Capture {i}"), true)).expect("add");
        t.store().set_embedding(&id, &vec_seeded(3), &vec_info()).expect("embed");
    }
    let counts = t.store().timeline_counts(&starts).expect("counts");
    let listed: Vec<i64> = starts
        .windows(2)
        .map(|d| t.store().timeline(d[0], d[1], 100).expect("timeline").len() as i64)
        .collect();
    assert_eq!(counts, listed);
    assert_eq!(counts, [2, 2, 0]);
}

#[test]
fn text_places_come_back_and_go_with_their_text() {
    let _why = br_testwhy::why!("D-113: saved places were never read back (a match arm took every value as empty); they come back unchanged, and a new text never keeps the places of the old one");
    let t = TempStore::new();
    let mut cap = screen(Utc::now() - ChronoDuration::minutes(5), "notes.exe", "Draft", true);
    cap.text = Some("first words".to_string());
    cap.places = Some(vec![1, 2, 3, 4, 5, 6, 7, 8]);
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    let id = t.store().add_screen_capture(&cap).expect("add");
    t.store().set_embedding(&id, &vec_seeded(1), &vec_info()).expect("embed");
    let places = || t.store().get(&id).expect("get").expect("row").places;
    assert_eq!(places(), [1, 2, 3, 4, 5, 6, 7, 8]);
    t.store().replace_capture_text(1, &id, "second words", "rev", false).expect("text");
    assert!(places().is_empty());
    t.store().set_text_places(1, &id, "first words", &[9]).expect("other text");
    assert!(places().is_empty());
    t.store().set_text_places(1, &id, "second words", &[9]).expect("places");
    assert_eq!(places(), [9]);
}

#[test]
fn a_screen_without_text_can_be_marked_as_read() {
    let _why = br_testwhy::why!("sweep 26 H4: a screen without text is stored with no text at all, so the places of its reading were never saved and Select text waited 21 s each time; an empty reading counts for it");
    let t = TempStore::new();
    let mut cap = screen(Utc::now() - ChronoDuration::minutes(5), "photos.exe", "Picture", true);
    cap.text = Some("old words".to_string());
    t.store().ensure_embedding_space(&vec_info()).expect("space");
    let id = t.store().add_screen_capture(&cap).expect("add");
    t.store().set_embedding(&id, &vec_seeded(1), &vec_info()).expect("embed");
    let places = || t.store().get(&id).expect("get").expect("row").places;
    t.store().set_text_places(1, &id, "", &[9]).expect("other text");
    assert!(places().is_empty());
    t.store().replace_capture_text(1, &id, " ", "rev", false).expect("text");
    t.store().set_text_places(1, &id, " ", &[9]).expect("places");
    assert_eq!(places(), [9]);
}
