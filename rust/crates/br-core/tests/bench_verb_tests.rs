// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! CommandProcessor tests for the UI-only `bench` verb.

mod common;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use br_contracts::{BenchReport, DataPaths, Envelope};
use br_core::{
    BlobCipher, CancelToken, CommandDeps, CommandProcessor, PipeClient, PipeKind, PipeServer,
    RecLimits, Recommender,
};

use common::a3::{FakeAgent, FakeEmbedder, FakeThumbs, VerbFixture, profile_this_pc, test_pipe_name};

#[test]
fn bench_full_returns_report_with_search_and_recommendations() {
    let _why = br_testwhy::why!("documented: bench full returns single-line JSON BenchReport with UTC timestamp, search metrics and recommendations (agents.md 2.2, 3.4)");
    let f = VerbFixture::new();
    let mut ui = VerbFixture::ui();
    let reply = f.p.handle(&mut ui, "bench full", &CancelToken::none());
    assert!(!reply.line.contains('\n'));
    let (ok, data, error) = Envelope::parse(&reply.line).unwrap();
    assert!(ok);
    assert!(error.is_none());

    let report: BenchReport = serde_json::from_value(data.unwrap()).unwrap();
    assert!(!report.recommendations.is_empty());
    assert!(
        report
            .recommendations
            .iter()
            .any(|r| r.key == "replay.encoder" && r.value == "\"av1\"")
    );
    let search = report.search.expect("search bench");
    assert_eq!(1, search.rows);
    assert!(search.vector_ms >= 0.0);
    assert!(search.hybrid_ms >= 0.0);
    assert_eq!(profile_this_pc().hardware.cpu, report.hardware.cpu);
    assert!(reply.line.contains("\"ts\":\""));
    let idx = reply.line.find("\"ts\":\"").unwrap() + 6;
    let end = reply.line[idx..].find('"').unwrap() + idx;
    assert!(reply.line[idx..end].ends_with('Z'));
}

#[test]
fn bench_full_recommends_from_live_settings() {
    let _why = br_testwhy::why!("C-1 (edaf4e3, eaf1a4f): bench full recommended from saved settings instead of live effective performance-mode settings (agents.md 3.4, 5)");
    let f = VerbFixture::new();
    let mut stored = f.settings.current();
    stored.performance.mode = "throttled".to_string();
    stored.performance.battery_mode = "throttled".to_string();
    stored.performance.custom.clear();
    stored.replay.fps = 60;
    assert_eq!(None, f.settings.replace(stored).unwrap());
    let live = f.settings.effective();
    let saved = f.settings.current();
    assert_ne!(live.replay.fps, saved.replay.fps);
    assert_ne!(live.budget.rec_cpu_limit_pct, saved.budget.rec_cpu_limit_pct);

    let mut ui = VerbFixture::ui();
    let (ok, data, error) = f.call(&mut ui, "bench full");
    assert!(ok, "{error:?}");
    let report: BenchReport = serde_json::from_value(data.unwrap()).unwrap();
    let mut bare = report.clone();
    bare.recommendations.clear();
    let limits = |s: &br_contracts::Settings| RecLimits {
        cpu_limit_pct: s.budget.rec_cpu_limit_pct,
        realtime_share: s.budget.rec_realtime_share,
    };
    let from_live = Recommender::recommend_with(&bare, &live, limits(&live));
    let from_saved = Recommender::recommend_with(&bare, &saved, limits(&saved));
    assert_ne!(from_live, from_saved);
    assert_eq!(from_live, report.recommendations);
}

#[test]
fn bench_full_skips_search_when_store_locked_or_closed() {
    let _why = br_testwhy::why!("documented: bench full skips store search benchmark when store is locked or closed (agents.md 2.2, 3.4)");
    let f = VerbFixture::new();
    f.store_open.store(false, Ordering::Release);
    let mut ui = VerbFixture::ui();
    let (ok, data, error) = f.call(&mut ui, "bench full");
    assert!(ok);
    assert!(error.is_none());
    let report: BenchReport = serde_json::from_value(data.unwrap()).unwrap();
    assert!(report.search.is_none());
}

#[test]
fn bench_last_before_any_run_is_not_found() {
    let _why = br_testwhy::why!("df0a35a: bench last before any saved report must return exact wire error Not found. (agents.md 2.2, 3.6)");
    let f = VerbFixture::new();
    let mut ui = VerbFixture::ui();
    let (_, _, err) = f.call(&mut ui, "bench last");
    assert_eq!(Some(CommandProcessor::ERR_NOT_FOUND.to_string()), err);
}

#[test]
fn bench_last_returns_saved_report() {
    let _why = br_testwhy::why!("documented: bench last returns the saved BenchReport from the last completed bench full run (agents.md 2.2)");
    let f = VerbFixture::new();
    let mut ui = VerbFixture::ui();
    let full = f.call(&mut ui, "bench full");
    assert!(full.0);
    let last = f.call(&mut ui, "bench last");
    assert!(last.0);
    assert_eq!(full.1, last.1);
}

#[test]
fn saved_report_is_encrypted() {
    let _why = br_testwhy::why!("documented: cache/bench.json is stored encrypted with BlobCipher so hardware and recommendation details are not plaintext on disk (agents.md 2.2, 3.4)");
    let f = VerbFixture::new();
    let mut ui = VerbFixture::ui();
    assert!(f.call(&mut ui, "bench full").0);
    let path = DataPaths::bench_report(f.home.path());
    assert!(path.exists());
    let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
    assert!(!text.contains("replay.encoder"));
    assert!(!text.contains("Intel(R) Graphics"));
    assert!(!text.contains("R_encoder_realtime"));
}

#[test]
fn bench_last_survives_a_new_processor() {
    let _why = br_testwhy::why!("documented: encrypted cache/bench.json persists and decrypts across CommandProcessor restarts (agents.md 3.4)");
    let f = VerbFixture::new();
    let mut ui = VerbFixture::ui();
    let full = f.call(&mut ui, "bench full");
    assert!(full.0);

    let st_clone = f.store.clone();
    let p2 = CommandProcessor::new(CommandDeps {
        settings: f.settings.clone(),
        store: Arc::new(move || Some(st_clone.clone())),
        keys: f.vault.clone(),
        agent: f.agent.clone(),
        embedder: Arc::new(FakeEmbedder::new()),
        thumbnailer: Arc::new(FakeThumbs::new()),
        purge_all: Arc::new(|_| 0),
        purge_all_undeleted: None,
        blobs: Some(Arc::new(BlobCipher::from_vault(f.vault.clone()))),
        home: Some(f.home.path().to_path_buf()),
        password: None,
        ai_key: None,
        describer: None,
        redactor: None,
        chat_http: None,
        chat_providers: None,
    });
    let r = p2.handle(&mut ui, "bench last", &CancelToken::none());
    let (ok, data, error) = Envelope::parse(&r.line).unwrap();
    assert!(ok);
    assert!(error.is_none());
    assert_eq!(full.1, data);
}

#[test]
fn bench_bad_argument_gives_usage() {
    let _why = br_testwhy::why!("documented: invalid bench subcommand arguments return exact USAGE_BENCH wire error (agents.md 2.2)");
    let f = VerbFixture::new();
    let mut ui = VerbFixture::ui();
    assert_eq!(
        Some(CommandProcessor::USAGE_BENCH.to_string()),
        f.call(&mut ui, "bench nope").2
    );
    assert_eq!(
        Some(CommandProcessor::USAGE_BENCH.to_string()),
        f.call(&mut ui, "bench full extra").2
    );
}

#[test]
fn bench_cancel_is_a_short_ui_verb() {
    let _why = br_testwhy::why!("D-6 (edaf4e3): bench cancel must be a short UI verb so the UI can abort an in-progress bench full run (agents.md 2.2, 5)");
    let f = VerbFixture::new();
    let mut ui = VerbFixture::ui();
    let (ok, _, error) = f.call(&mut ui, "bench cancel");
    assert!(ok, "{error:?}");
    assert!(!CommandProcessor::is_long_running(PipeKind::Ui, "bench cancel"));
}

#[test]
fn long_running_detection() {
    let _why = br_testwhy::why!("documented: only UI-pipe bench full is classified as long-running and exempt from short request timeout (agents.md 2.2)");
    assert!(CommandProcessor::is_long_running(PipeKind::Ui, "bench full"));
    assert!(CommandProcessor::is_long_running(PipeKind::Ui, "BENCH  FULL"));
    assert!(!CommandProcessor::is_long_running(PipeKind::Ui, "bench"));
    assert!(!CommandProcessor::is_long_running(PipeKind::Ui, "bench last"));
    assert!(!CommandProcessor::is_long_running(PipeKind::Public, "bench full"));
    assert!(!CommandProcessor::is_long_running(PipeKind::Mcp, "bench full"));
}

#[test]
fn only_history_reads_hold_the_ui_open() {
    let _why = br_testwhy::why!("N6/N7 (d9cd1f5): ui_busy held UI unlocked during model/update downloads and bench; holds_ui must cover history reads only (agents.md 5)");
    for line in ["export a.zip", "replay export 1 a.mp4", "chat send hi", "search cats", "describe send 3"] {
        assert!(CommandProcessor::holds_ui(line), "{line}");
    }
    for line in ["models download full", "update download", "update check", "bench full", "BENCH FULL"] {
        assert!(!CommandProcessor::holds_ui(line), "{line}");
    }
}

#[test]
fn bench_full_is_not_cut_by_request_timeout_and_cancels_when_pipe_closes() {
    let _why = br_testwhy::why!("6368726: cancelled bench kept worker busy for minutes; closing the UI pipe must cancel bench full while normal requests do not time it out (agents.md 2.2, 5)");
    let f = VerbFixture::new();
    f.agent.block_full_bench.store(true, Ordering::Release);
    let name = test_pipe_name("benchui");
    let p_srv = f.p.clone();
    let server = PipeServer::new(
        &name,
        PipeKind::Ui,
        |_| true,
        move |conn, ct| p_srv.serve(conn, &ct),
        None,
    );
    server.start().unwrap();

    let stream = PipeClient::connect_raw(&name, 2000).unwrap();
    stream
        .write_line("bench full", None, &CancelToken::none())
        .unwrap();
    assert!(FakeAgent::wait_flag(
        &f.agent.full_bench_started,
        Duration::from_secs(10)
    ));

    thread::sleep(Duration::from_millis(300));
    assert!(!*f.agent.full_bench_cancelled.0.lock().unwrap());

    stream.close();
    drop(stream);
    assert!(FakeAgent::wait_flag(
        &f.agent.full_bench_cancelled,
        Duration::from_secs(10)
    ));
    server.stop();
}
