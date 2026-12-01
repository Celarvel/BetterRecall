// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Port of tests/BetterRecall.Worker.Tests/EndToEndTests.cs: runs the built BetterRecall.Worker.exe
//! from the layout (`BR_LAYOUT_DIR`). The positive cases stage `<install>\BetterRecall.Agent.exe`
//! (br-fake-agent under that name) and `<install>\worker\` (a copy of the built worker), so the
//! worker's server-image check passes for the right reason. Skips with a message when no layout.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use br_conformance::require_layout;
use br_conformance::worker::{
    ChildGuard, StagedInstall, WorkerFiles, WorkerServer, install_embedding_gemma, install_nsfw,
    install_vad, scoped, write_settings,
};
use br_contracts::{DataPaths, InstallLayout, PipeNames};
use chrono::{Local, TimeDelta};

const FAKE_AGENT: &str = env!("CARGO_BIN_EXE_br-fake-agent");

fn stage(tag: &str, layout: &Path, files: WorkerFiles) -> StagedInstall {
    let worker_dir = layout.join("worker");
    StagedInstall::stage(tag, &worker_dir, Path::new(FAKE_AGENT), files).expect("stage install")
}

/// The worker exe straight from the layout (read-only use: it writes only under `--home`).
fn direct_worker_exe(layout: &Path) -> PathBuf {
    InstallLayout::full(layout, InstallLayout::WORKER_EXE)
}

/// Runs the staged fake agent and returns the lines of its out file.
fn run_agent(
    install: &StagedInstall,
    home: &Path,
    out: &Path,
    extra: &[&str],
    timeout: Duration,
) -> Vec<String> {
    let mut cmd = Command::new(install.agent_exe());
    cmd.arg(install.worker_exe())
        .arg(home)
        .arg(out)
        .args(extra)
        // Keeps anything that falls back to the default data folder inside the test home.
        .env(DataPaths::HOME_ENV, home);
    let mut agent = ChildGuard::new(cmd.spawn().expect("start fake agent"));
    assert!(
        agent.wait_timeout(timeout).is_some(),
        "fake agent timed out"
    );
    let text = fs::read_to_string(out).expect("read fake agent output");
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    for l in &lines {
        println!("{l}");
    }
    lines
}

fn worker_logs(home: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(DataPaths::logs_dir(home))
        .expect("read logs dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            n.starts_with("worker-") && n.ends_with(".log")
        })
        .collect();
    v.sort();
    v
}

fn single_log_text(home: &Path) -> String {
    let logs = worker_logs(home);
    assert_eq!(1, logs.len(), "expected one worker log: {logs:?}");
    fs::read_to_string(&logs[0]).expect("read worker log")
}

fn set_mtime(path: &Path, t: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(t))
        .expect("set mtime");
}

#[test]
fn worker_exe_fake_mode_end_to_end_with_hardening() {
    let layout = require_layout!();
    let install = stage("e2e-layout", &layout, WorkerFiles::FakeOnly);
    let scratch = scoped("e2e");
    let root = scratch.path();

    // Seed 16 old logs + an oversized (10 MiB) today log so startup exercises C8 pruning & rotation.
    let home = root.join("home");
    write_settings(&home, |s| {
        s.inference.fake = true;
        s.security.memory_isolation = true;
        s.governance.eco_qos = true;
        s.index.dim = 256;
        s.log.level = "debug".into();
    });
    let before = Local::now();
    let logs_dir = DataPaths::logs_dir(&home);
    fs::create_dir_all(&logs_dir).expect("create logs dir");
    let mut oldest = None;
    for i in 1..=16 {
        let old_date = before + TimeDelta::days(-30 + i);
        let old = logs_dir.join(format!("worker-{}.log", old_date.format("%Y%m%d")));
        oldest.get_or_insert_with(|| old.clone());
        fs::write(&old, "old\n").expect("write old log");
        set_mtime(&old, old_date.into());
    }
    let today = before.format("%Y%m%d").to_string();
    let oversized = logs_dir.join(format!("worker-{today}.log"));
    fs::File::create(&oversized)
        .and_then(|f| f.set_len(10 * 1024 * 1024))
        .expect("create oversized log");
    set_mtime(&oversized, before.into());

    let lines = run_agent(
        &install,
        &home,
        &root.join("out.txt"),
        &[],
        Duration::from_secs(90),
    );
    assert_eq!(7, lines.len(), "{lines:#?}");
    assert!(lines[0].contains(r#""ep":"fake""#), "{}", lines[0]);
    assert!(lines[1].contains(r#""dim":256"#), "{}", lines[1]);
    assert!(lines[1].ends_with("payload=1024"), "{}", lines[1]);
    assert!(lines[3].ends_with("payload=1024"), "{}", lines[3]);
    assert!(lines[4].contains(r#""speech":true"#), "{}", lines[4]);
    assert!(lines[5].contains(r#""ok":true"#), "{}", lines[5]);
    assert_eq!("exit=0", lines[6]);

    let files = worker_logs(&home);
    assert_eq!(14, files.len(), "{files:#?}");
    assert!(!oldest.expect("oldest log").exists());
    let active = if Local::now().date_naive() == before.date_naive() {
        let prefix = format!("worker-{today}-");
        let rotated: Vec<&PathBuf> = files
            .iter()
            .filter(|f| {
                f.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(&prefix))
            })
            .collect();
        assert_eq!(1, rotated.len(), "{files:#?}");
        rotated[0].clone()
    } else {
        files
            .iter()
            .max_by_key(|f| fs::metadata(f).and_then(|m| m.modified()).ok())
            .expect("a log")
            .clone()
    };
    let text = fs::read_to_string(&active).expect("read active log");
    println!("{text}");
    assert!(text.contains("start settings="), "{text}");
    assert!(text.contains("hardening applied=["), "{text}");
    assert!(!text.contains("hello world"), "content in logs: {text}");

    // Sweep 4 C5 + A-M3: agent settings on stdin win over settings.json, and bench/embed replies name the embedder.
    let space_home = root.join("home-space");
    write_settings(&space_home, |s| {
        s.inference.fake = false;
        s.index.dim = 768;
        s.security.memory_isolation = false;
    });
    let agent_keys =
        r#"{"inference":{"fake":true},"index":{"dim":512},"security":{"memoryIsolation":false}}"#;
    let space = run_agent(
        &install,
        &space_home,
        &root.join("out-space.txt"),
        &["--space", "--settings", agent_keys],
        Duration::from_secs(90),
    );
    assert_eq!(5, space.len(), "{space:#?}");
    assert!(space[0].contains(r#""ep":"fake""#), "{}", space[0]);
    assert!(space[0].contains(r#""dim":512"#), "{}", space[0]);
    assert!(
        space[1].contains(r#""model":"fake/embeddinggemma-2""#),
        "{}",
        space[1]
    ); // bench
    assert!(space[1].contains(r#""device":"CPU""#), "{}", space[1]);
    assert!(
        space[2].contains(r#""model":"fake/embeddinggemma-2""#),
        "{}",
        space[2]
    ); // embed_text
    assert!(space[2].contains(r#""revision":"fake-1""#), "{}", space[2]);
    assert!(space[2].ends_with("payload=2048"), "{}", space[2]); // 512 floats
    assert_eq!("exit=0", space[4]);
    let space_log = single_log_text(&space_home);
    assert!(space_log.contains("start settings=agent "), "{space_log}");
    assert!(space_log.contains(" fake=True "), "{space_log}");
}

/// SF1 (review): --settings-stdin with input that is missing, not JSON or too large: the real
/// worker exe exits with 2 (bad arguments or settings) instead of running on defaults.
fn bad_settings_input(kind: &str) {
    let layout = require_layout!();
    let scratch = scoped("s4w-bad");
    let home = scratch.path().join("home");
    let mut worker = ChildGuard::new(
        Command::new(direct_worker_exe(&layout))
            .args(["--pipe", &PipeNames::new_worker(), "--home"])
            .arg(&home)
            .arg("--settings-stdin")
            .env(DataPaths::HOME_ENV, &home)
            .stdin(Stdio::piped())
            .spawn()
            .expect("start worker"),
    );
    let input: Vec<u8> = match kind {
        "garbage" => b"{ not json".to_vec(),
        "huge" => format!(r#"{{"log":{{"level":"{}"}}}}"#, "a".repeat(70_000)).into_bytes(),
        _ => Vec::new(),
    };
    if let Some(mut stdin) = worker.child().stdin.take() {
        let _ = stdin.write_all(&input); // the worker may already have exited
    }
    let st = worker
        .wait_timeout(Duration::from_secs(30))
        .expect("worker did not exit");
    assert_eq!(Some(2), st.code());
    let log = single_log_text(&home);
    assert!(log.contains("settings from the agent"), "{log}");
    assert!(!log.contains("start settings="), "{log}");
}

#[test]
fn worker_exe_exits_on_bad_settings_input_missing() {
    bad_settings_input("missing");
}

#[test]
fn worker_exe_exits_on_bad_settings_input_garbage() {
    bad_settings_input("garbage");
}

#[test]
fn worker_exe_exits_on_bad_settings_input_huge() {
    bad_settings_input("huge");
}

/// Real mode in the real exe with memory isolation on: OpenVINO, ONNX Runtime and the image
/// decoders must still load under the mitigation policies (child processes blocked, strict
/// handles, DLL search limited to app dir + System32).
#[test]
fn worker_exe_real_mode_loads_runtimes_under_hardening() {
    let layout = require_layout!();
    let install = stage("e2ereal", &layout, WorkerFiles::All);
    let root = install.scratch().to_path_buf();
    let home = root.join("home");
    write_settings(&home, |s| {
        s.inference.fake = false;
        s.security.memory_isolation = true;
        s.index.dim = 768;
    });
    let models = home.join("models");
    install_embedding_gemma(&models);
    install_nsfw(&models);
    install_vad(&models);
    let lines = run_agent(
        &install,
        &home,
        &root.join("out.txt"),
        &[],
        Duration::from_secs(180),
    );
    println!("{}", single_log_text(&home));
    assert!(lines.len() >= 7, "{lines:#?}");
    assert!(lines[0].contains(r#""ep":"OpenVINO""#), "{}", lines[0]);
    assert!(lines[1].ends_with("payload=3072"), "{}", lines[1]);
    assert!(lines[3].ends_with("payload=3072"), "{}", lines[3]);
    assert!(
        lines[4].contains("Model not installed: whisper-large-v3-turbo."),
        "{}",
        lines[4]
    );
    assert_eq!("exit=0", lines[6]);
}

#[test]
fn worker_exe_rejects_a_pipe_server_that_is_not_the_agent() {
    let layout = require_layout!();
    let exe = direct_worker_exe(&layout);
    let scratch = scoped("reject");
    let home = scratch.path().join("home");
    write_settings(&home, |s| s.inference.fake = true);
    let name = PipeNames::new_worker();
    let server = WorkerServer::create(&name, Duration::from_secs(30)).expect("create pipe");
    let mut p = ChildGuard::new(
        Command::new(&exe)
            .args(["--pipe", &name, "--home"])
            .arg(&home)
            .env(DataPaths::HOME_ENV, &home)
            .spawn()
            .expect("start worker"),
    );
    server.accept().expect("worker connects");
    let st = p
        .wait_timeout(Duration::from_secs(30))
        .expect("worker did not exit");
    assert_eq!(Some(4), st.code());

    let mut bad = ChildGuard::new(
        Command::new(&exe)
            .args(["--pipe", "not-a-worker-pipe", "--home"])
            .arg(&home)
            .env(DataPaths::HOME_ENV, &home)
            .spawn()
            .expect("start worker"),
    );
    let st = bad
        .wait_timeout(Duration::from_secs(30))
        .expect("worker did not exit");
    assert_eq!(Some(2), st.code());
}
