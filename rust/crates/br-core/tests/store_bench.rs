// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ported `BenchmarkTests.cs`: 250k × 768-d search latency and binary-prefilter recall benchmark.

mod common;

use std::time::Instant;

use br_contracts::{SearchMode, SearchRequest};
use br_core::{Ids, VectorFilter};
use chrono::{Duration as ChronoDuration, Utc};

use common::{TempStore, vec_info, vec_near, vec_seeded};

#[test]
#[ignore = "benchmark, minutes"]
fn search_latency_at_250k_rows() {
    let _why = br_testwhy::why!("documented: 250k-row search stays under 100 ms median with >=0.90 binary prefilter recall (agents.md 3.4)");
    const TOTAL: usize = 250_000;
    const BATCH: usize = 10_000;
    let mut t = TempStore::new();
    let info = vec_info();
    let start_ts = Utc::now() - ChronoDuration::days(30);
    let apps = ["chrome.exe", "code.exe", "teams.exe", "outlook.exe", "slack.exe"];

    let mut planted_queries = Vec::new();
    for q_idx in 0..20 {
        let qv = vec_seeded(10_000 + q_idx);
        planted_queries.push((q_idx, qv));
    }

    let t_ins = Instant::now();
    for batch_start in (0..TOTAL).step_by(BATCH) {
        let batch_end = (batch_start + BATCH).min(TOTAL);
        let rows: Vec<_> = (batch_start..batch_end)
            .map(|i| {
                let ts = start_ts + ChronoDuration::seconds((i as i64) * 10);
                let app = apps[i % apps.len()].to_string();
                let title = if i % 500 == 0 {
                    format!("Quarterly invoice report #{i}")
                } else {
                    format!("Window title #{i}")
                };
                let v = if i < planted_queries.len() {
                    vec_near(&planted_queries[i].1, (i as i32) + 1)
                } else {
                    vec_seeded((i as i32) + 100_000)
                };
                (ts, app, title, v)
            })
            .collect();
        t.store().insert_synthetic(rows, &info).expect("insert_synthetic");
    }
    let _insert_ms = t_ins.elapsed().as_millis();

    t.reopen();
    assert_eq!(TOTAL, t.store().index().count());

    let median_ms = |mut samples: Vec<f64>| -> f64 {
        samples.sort_by(|a, b| a.total_cmp(b));
        samples[samples.len() / 2]
    };

    let mut scan_times = Vec::new();
    let mut hits_found = 0usize;
    for (q_idx, qv) in &planted_queries {
        let sw = Instant::now();
        let cands = t.store().index().scan(qv, VectorFilter::ALL, 400);
        scan_times.push(sw.elapsed().as_secs_f64() * 1000.0);
        assert!(!cands.is_empty());
        let want_rid = (*q_idx as i64) + 1;
        if cands.iter().any(|c| c.rid == want_rid) {
            hits_found += 1;
        }
    }
    assert!(
        median_ms(scan_times) < 100.0,
        "binary scan median must stay under 100 ms"
    );
    let recall = (hits_found as f64) / (planted_queries.len() as f64);
    assert!(recall >= 0.90, "binary prefilter recall {recall:.2} < 0.90");

    for (mode, app_filter) in [
        (SearchMode::Vector, None),
        (SearchMode::Hybrid, None),
        (SearchMode::Text, None),
        (SearchMode::Hybrid, Some("chrome.exe".to_string())),
    ] {
        let mut times = Vec::new();
        for (q_idx, qv) in planted_queries.iter().take(10) {
            let sw = Instant::now();
            let resp = t
                .store()
                .search(
                    &SearchRequest {
                        q: "invoice".to_string(),
                        limit: Some(20),
                        offset: None,
                        from: None,
                        to: None,
                        app: app_filter.clone(),
                        kind: None,
                        mode,
                        site: None,
                    },
                    qv,
                    20,
                    64 * 1024,
                )
                .expect("search");
            times.push(sw.elapsed().as_secs_f64() * 1000.0);
            assert!(resp.results.len() <= 20);
            if mode == SearchMode::Vector && app_filter.is_none() {
                assert!(!resp.results.is_empty());
                let want_id = Ids::new('s', start_ts + ChronoDuration::seconds((*q_idx as i64) * 10));
                assert_eq!(want_id, resp.results[0].id);
            }
        }
        assert!(
            median_ms(times) < 100.0,
            "mode={mode:?} app={app_filter:?} median exceeded 100 ms"
        );
    }
}

#[test]
#[ignore = "benchmark"]
fn stats_cost_at_30k_rows() {
    let _why = br_testwhy::why!("O53-06 (fea80a7): count(*) on encrypted vectors took 330 ms at 30k rows on 5 s status tick; ix_vectors_dim keeps stats count cheap");
    const TOTAL: usize = 30_000;
    let mut t = TempStore::new();
    let info = vec_info();
    let start_ts = Utc::now() - ChronoDuration::days(3);
    for batch_start in (0..TOTAL).step_by(10_000) {
        let rows: Vec<_> = (batch_start..batch_start + 10_000)
            .map(|i| {
                let ts = start_ts + ChronoDuration::seconds(i as i64 * 10);
                (ts, "chrome.exe".to_string(), format!("Window title #{i}"), vec_seeded(i as i32))
            })
            .collect();
        t.store().insert_synthetic(rows, &info).expect("insert_synthetic");
    }
    t.reopen();
    let mut ms = Vec::new();
    for _ in 0..5 {
        let s = Instant::now();
        let st = t.store().stats().expect("stats");
        ms.push(s.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(TOTAL as i64, st.vectors);
    }
    eprintln!("stats ms: {ms:?}");
}

#[test]
#[ignore = "benchmark, minutes"]
fn text_search_latency_at_250k_captures() {
    let _why = br_testwhy::why!("sweep21 C2: filters inside the text query must not make a search slower; prints the median per query and filter at 250k captures with screen text");
    const TOTAL: i64 = 250_000;
    const STEP_MS: i64 = 30_000;
    let key = [7u8; 32];
    let dir = common::test_tmp_root().join("text-bench");
    let now_file = dir.join("start");
    let fresh = !now_file.exists();
    if fresh {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("bench folder");
        drop(br_core::EncryptedStore::open(&dir, move || key.to_vec(), None).expect("create"));
        let first = Utc::now().timestamp_millis() - TOTAL * STEP_MS;
        let c = br_core::Connection::open(&br_contracts::DataPaths::store_db(&dir)).expect("raw");
        c.exec_batch("PRAGMA cipher='sqlcipher'; PRAGMA legacy=4;").expect("cipher");
        c.exec_batch(&format!("PRAGMA key=\"x'{}'\"", common::hex_upper(&key))).expect("key");
        c.exec_batch("PRAGMA cache_size=-200000; BEGIN").expect("begin");
        let mut cap = c
            .prepare(
                "INSERT INTO captures(rid, id, ts, kind, app, app_lc, exe, title, text, monitor, width, height, dhash, duration_ms, state, has_keyframe, keep_keyframe, kf_month, site)
                 VALUES($rid, $id, $ts, $kind, $app, $app, '', $title, $text, 0, 0, 0, 0, 0, 1, 0, 1, NULL, $site)",
            )
            .expect("captures");
        let mut fts = c
            .prepare("INSERT INTO fts(rowid, title, app, text) VALUES($rid, $title, $app, $text)")
            .expect("fts");
        let mut x = 88_172_645_463_325_252u64;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        for i in 0..TOTAL {
            let app = ["chrome.exe", "code.exe", "teams.exe", "outlook.exe", "rare.exe"]
                [if i % 1000 == 0 { 4 } else { (i % 4) as usize }];
            let (kind, tag) = if i % 20 == 0 { (1, 'a') } else { (0, 's') };
            let site = if i % 4 == 0 { "example.com" } else { "" };
            let mut text = String::from("file edit view ");
            for _ in 0..120 {
                let r = rnd(1000) + 1;
                let word = rnd(40_000 / r + 20);
                text.push_str(&format!("w{word} "));
            }
            if i % 5 == 0 {
                text.push_str("budget ");
            }
            if i % 2000 == 0 {
                text.push_str("zebra ");
            }
            let title = format!("Window {}", i % 300);
            let id = format!("{tag}_{i}");
            cap.reset().expect("reset");
            cap.bind_all(&[
                ("$rid", (i + 1).into()),
                ("$id", id.as_str().into()),
                ("$ts", (first + i * STEP_MS).into()),
                ("$kind", kind.into()),
                ("$app", app.into()),
                ("$title", title.as_str().into()),
                ("$text", text.as_str().into()),
                ("$site", site.into()),
            ])
            .expect("bind");
            cap.execute().expect("insert");
            fts.reset().expect("reset");
            fts.bind_all(&[
                ("$rid", (i + 1).into()),
                ("$title", title.as_str().into()),
                ("$app", app.into()),
                ("$text", text.as_str().into()),
            ])
            .expect("bind");
            fts.execute().expect("insert");
        }
        drop(cap);
        drop(fts);
        c.exec_batch("COMMIT").expect("commit");
        std::fs::write(&now_file, (first + TOTAL * STEP_MS).to_string()).expect("start");
    }
    let end = std::fs::read_to_string(&now_file).expect("start").parse::<i64>().expect("ms");
    let store = br_core::EncryptedStore::open(&dir, move || key.to_vec(), None).expect("open");
    let day = |d: i64| chrono::DateTime::from_timestamp_millis(end - d * 86_400_000);
    let base = SearchRequest {
        q: String::new(), limit: Some(20), offset: None, from: None, to: None, app: None, kind: None, mode: SearchMode::Text, site: None,
    };
    let app = |a: &str| Some(a.to_string());
    let filters = [
        ("none", base.clone()),
        ("last day", SearchRequest { from: day(1), ..base.clone() }),
        ("last 30 days", SearchRequest { from: day(30), ..base.clone() }),
        ("all days", SearchRequest { from: day(100), ..base.clone() }),
        ("app", SearchRequest { app: app("chrome.exe"), ..base.clone() }),
        ("rare app", SearchRequest { app: app("rare.exe"), ..base.clone() }),
        ("site", SearchRequest { site: app("example.com"), ..base.clone() }),
        ("audio", SearchRequest { kind: Some(vec![br_contracts::CaptureKind::Audio]), ..base.clone() }),
        ("screens", SearchRequest { kind: Some(vec![br_contracts::CaptureKind::Screen]), ..base.clone() }),
        ("app, site, 30 days, screens", SearchRequest {
            app: app("chrome.exe"), site: app("example.com"), from: day(30), kind: Some(vec![br_contracts::CaptureKind::Screen]), ..base.clone()
        }),
    ];
    for q in ["zebra", "w777", "budget", "file edit"] {
        for (name, f) in &filters {
            let req = SearchRequest { q: q.to_string(), ..f.clone() };
            let mut ms = Vec::new();
            let mut hits = 0;
            for _ in 0..5 {
                let sw = Instant::now();
                hits = store.search(&req, &[], 200, 1 << 20).expect("search").results.len();
                ms.push(sw.elapsed().as_secs_f64() * 1000.0);
            }
            ms.sort_by(|a, b| a.total_cmp(b));
            eprintln!("{q:10} {name:28} {:8.1} ms  {hits} hits", ms[2]);
        }
    }
}
