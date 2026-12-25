// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Sweep 6 G3 agent status contract tests:
//! - `pause` sets `userPaused` in status and `resume` clears it (br-agent).

mod common;

use std::sync::Arc;
use std::time::Duration;

use br_contracts::{
    CoreHostOptions, Envelope, ThumbData,
};
use br_core::{
    AgentControl, CancelToken, ClientSession, CommandDeps, CommandProcessor, CoreHost, EmbedError,
    PipeKind, QueryEmbedder, Thumbnailer, UnlockPassword,
};
use chrono::Utc;
use serde_json::json;

use br_agent::host::{AgentHost, AgentOptions, AutoStepOutcome};

use common::TempDir;

struct NoopEmbedder;
impl QueryEmbedder for NoopEmbedder {
    fn embed_query(&self, _text: &str, _ct: &CancelToken) -> Result<Vec<f32>, EmbedError> {
        Err(EmbedError::Failed("unused".to_string()))
    }
}

struct NoopThumbs;
impl Thumbnailer for NoopThumbs {
    fn get_thumb(&self, _id: &str, _width: i32, _ct: &CancelToken) -> Option<ThumbData> {
        None
    }
    fn clear_cache(&self) {}
}

fn make_agent(dir: &TempDir) -> (Arc<CoreHost>, Arc<AgentHost>, Arc<CommandProcessor>) {
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    core.keys().set_hello_available_for_test(true);
    let _ = core.keys().try_load_silent();
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    agent.set_capture_started_for_test(true);

    let core_for_store = core.clone();
    let password = Arc::new(UnlockPassword::with_options(
        dir.path(),
        Arc::new(Utc::now),
        1024,
        1,
        1,
    ));
    let proc = Arc::new(CommandProcessor::new(CommandDeps {
        settings: core.settings().clone(),
        store: Arc::new(move || core_for_store.store()),
        keys: core.keys().clone(),
        agent: agent.clone(),
        embedder: Arc::new(NoopEmbedder),
        thumbnailer: Arc::new(NoopThumbs),
        purge_all: Arc::new(|_| 0),
        purge_all_undeleted: None,
        blobs: None,
        home: Some(dir.path().to_path_buf()),
        password: Some(password),
        ai_key: None,
        describer: None,
        redactor: None,
        chat_http: None,
        chat_providers: None,
    }));
    (core, agent, proc)
}

#[test]
fn resume_after_the_panic_key_says_that_it_needs_an_unlock() {
    let _why = br_testwhy::why!("F6 0.8.0 Lite sandbox: 'betterrecall ipc resume' after the panic key answered ok with exit code 0 although BetterRecall stayed paused and locked");
    let dir = TempDir::new("panic-resume");
    let (core, agent, proc) = make_agent(&dir);
    assert_eq!(None, core.settings().try_update(&json!({"ipc": {"allowControl": true}})));
    let mut cli = ClientSession::new(PipeKind::Public, 1, r"C:\app\betterrecall.exe");
    let mut resume = || Envelope::parse(&proc.handle(&mut cli, "resume", &CancelToken::none()).line).unwrap();
    agent.pause(None, "ipc");
    assert!(resume().0);
    agent.pause(None, "ipc");
    agent.panic();
    let (ok, _, err) = resume();
    assert!(!ok);
    assert_eq!(Some(CommandProcessor::ERR_RESUME_LOCKED), err.as_deref());
    assert!(!agent.pause_controller().has("ipc") && agent.pause_controller().has("panic"));
    agent.pause_controller().clear("panic");
    assert!(resume().0);
    agent.shutdown();
    core.shutdown();
}

#[test]
fn the_panic_key_ends_a_bypass_and_the_window_sees_it() {
    let _why = br_testwhy::why!("0.8.0 bypass section 3 and 6: the panic key of the agent (hotkey, tray) must end every bypass at once and save it, a lock must not; the status names what is on, for the window only");
    let dir = TempDir::new("bypass-panic");
    let (core, agent, proc) = make_agent(&dir);
    UnlockPassword::with_options(dir.path(), Arc::new(Utc::now), 1024, 1, 1).set("secret1").unwrap();
    let mut ui = ClientSession::new(PipeKind::Ui, 1, r"C:\app\BetterRecall.UI.exe");
    let mut call = |line: &str| Envelope::parse(&proc.handle(&mut ui, line, &CancelToken::none()).line).unwrap();
    assert!(agent.get_status().bypass.is_none());
    assert_eq!(None, core.settings().try_update(&json!({"security": {"unlockMethod": "password"}})));
    assert!(core.open_store_if_loaded(&CancelToken::none()).unwrap());
    assert!(call("unlock secret1").0);
    let (ok, _, err) = call(r#"bypass {"features":["gate","programs"],"minutes":5}"#);
    assert!(ok, "{err:?}");
    let on = |a: &AgentHost| a.get_status().bypass.unwrap_or_default().len();
    assert_eq!(2, on(&agent));
    assert!(call("status").1.unwrap()["bypass"].is_array());
    let mut cli = ClientSession::new(PipeKind::Public, 1, r"C:\app\betterrecall.exe");
    let (ok, data, _) = Envelope::parse(&proc.handle(&mut cli, "status", &CancelToken::none()).line).unwrap();
    assert!(ok && data.unwrap().get("bypass").is_none());
    agent.lock();
    assert_eq!(2, on(&agent), "a lock does not end it");
    agent.panic();
    assert_eq!(0, on(&agent));
    assert!(core.settings().current().security.bypass.is_empty());
    agent.shutdown();
    core.shutdown();
}

#[test]
fn pause_sets_user_paused_and_resume_clears_it() {
    let _why = br_testwhy::why!("documented: pause sets paused/userPaused/pauseReason=user in AgentStatus and resume clears them over UI pipe (930ba66, agents.md 2.2)");
    let dir = TempDir::new("user-paused");
    let (core, agent, proc) = make_agent(&dir);

    let st0 = agent.get_status();
    assert!(!st0.paused);
    assert!(!st0.user_paused);

    agent.pause(Some(Duration::from_secs(60)), "user");
    let st1 = agent.get_status();
    assert!(st1.paused);
    assert!(st1.user_paused);
    assert_eq!(Some("user".to_string()), st1.pause_reason);

    agent.resume("user");
    let st2 = agent.get_status();
    assert!(!st2.paused);
    assert!(!st2.user_paused);

    let mut ui = ClientSession::new(PipeKind::Ui, 1, r"C:\app\BetterRecall.UI.exe");
    let r = proc.handle(&mut ui, "pause 60", &CancelToken::none());
    assert!(Envelope::parse(&r.line).unwrap().0);
    let r = proc.handle(&mut ui, "status", &CancelToken::none());
    let (ok, d, _) = Envelope::parse(&r.line).unwrap();
    assert!(ok);
    let d = d.unwrap();
    assert_eq!(true, d["paused"]);
    assert_eq!(true, d["userPaused"]);
    assert_eq!("user", d["pauseReason"]);

    let r = proc.handle(&mut ui, "resume", &CancelToken::none());
    assert!(Envelope::parse(&r.line).unwrap().0);
    let r = proc.handle(&mut ui, "status", &CancelToken::none());
    let (ok, d, _) = Envelope::parse(&r.line).unwrap();
    assert!(ok);
    let d = d.unwrap();
    assert_eq!(false, d["paused"]);
    assert_eq!(false, d["userPaused"]);

    agent.shutdown();
    core.shutdown();
}

#[test]
fn a_pause_does_not_end_the_text_recognition_off_warning_m7() {
    let _why = br_testwhy::why!("M7 review: the warning ended with every pause, so a banner that the user had closed came back after each pause longer than 60 seconds; it stays reported while capture is paused");
    let dir = TempDir::new("ocr-off-pause");
    let settings = json!({ "capture": { "consented": true, "enabled": true }, "ocr": { "enabled": false }, "privacy": { "redactCards": true } });
    std::fs::write(dir.path().join("settings.json"), settings.to_string()).unwrap();
    let (core, agent, _proc) = make_agent(&dir);
    let reported = || agent.get_status().warnings.unwrap_or_default().contains(&"ocr-off".to_string());

    assert!(reported());
    agent.pause_controller().set("user", None);
    assert!(agent.get_status().paused);
    assert!(reported(), "paused");
    agent.pause_controller().clear("user");
    assert!(reported(), "resumed");

    agent.shutdown();
    core.shutdown();
}

#[test]
fn storage_paused_status_mapping_reports_paused_with_reason_storage() {
    let _why = br_testwhy::why!("documented: storage pause sets paused=true, capturing=false, userPaused=false, and pauseReason=storage in AgentStatus (930ba66, agents.md 2.2)");
    let dir = TempDir::new("storage-paused");
    let (core, agent, proc) = make_agent(&dir);

    agent.pause_controller().set("storage", None);

    let st = agent.get_status();
    assert!(st.paused);
    assert!(!st.capturing);
    assert!(!st.user_paused);
    assert_eq!(Some("storage".to_string()), st.pause_reason);

    let mut ui = ClientSession::new(PipeKind::Ui, 1, r"C:\app\BetterRecall.UI.exe");
    let r = proc.handle(&mut ui, "status", &CancelToken::none());
    let (ok, d, _) = Envelope::parse(&r.line).unwrap();
    assert!(ok);
    let d = d.unwrap();
    assert_eq!(true, d["paused"]);
    assert_eq!("storage", d["pauseReason"]);
    assert_eq!(false, d["userPaused"]);

    agent.shutdown();
    core.shutdown();
}

#[test]
fn agent_status_over_command_processor_reports_unlock_needs_transitions() {
    let _why = br_testwhy::why!("5726e65 (930ba66): UI must derive unlock mode from status.unlockNeeds; transitions none -> password -> none across lock and unlock (agents.md 2.2)");
    let dir = TempDir::new("unlock-needs");
    let (core, agent, proc) = make_agent(&dir);
    let mut ui = ClientSession::new(PipeKind::Ui, 1, r"C:\app\BetterRecall.UI.exe");

    agent.open_read_gate();
    let (_, d, _) = Envelope::parse(&proc.handle(&mut ui, "status", &CancelToken::none()).line).unwrap();
    assert_eq!("none", d.unwrap()["unlockNeeds"]);

    let (ok, _, _) = Envelope::parse(
        &proc
            .handle(&mut ui, r#"password set {"new":"agent-pw-123"}"#, &CancelToken::none())
            .line,
    )
    .unwrap();
    assert!(ok);
    assert!(
        core.settings()
            .try_update(&json!({"security": {"unlockMethod": "password"}}))
            .is_none()
    );
    agent.lock();
    let (_, d, _) = Envelope::parse(&proc.handle(&mut ui, "status", &CancelToken::none()).line).unwrap();
    assert_eq!("password", d.unwrap()["unlockNeeds"]);

    let (ok, _, _) = Envelope::parse(
        &proc
            .handle(&mut ui, "unlock agent-pw-123", &CancelToken::none())
            .line,
    )
    .unwrap();
    assert!(ok);
    let (_, d, _) = Envelope::parse(&proc.handle(&mut ui, "status", &CancelToken::none()).line).unwrap();
    assert_eq!("none", d.unwrap()["unlockNeeds"]);

    agent.shutdown();
    core.shutdown();
}

#[test]
fn an_unlock_with_the_passphrase_answers_after_the_store_is_open() {
    let _why = br_testwhy::why!("Optiplex A: after a restart the passphrase was accepted while the store was still opening, so Timeline, Replays and AI Ask loaded once, got 'Store is not open.' and stayed empty; unlock answers when the store is open");
    for security in [
        json!({"keyProtection": "passphrase", "requireUnlock": false}),
        json!({"keyProtection": "passphrase", "unlockMethod": "password"}),
    ] {
        let dir = TempDir::new("unlock-store-open");
        std::fs::write(
            br_contracts::DataPaths::settings_file(dir.path()),
            json!({ "security": security }).to_string(),
        )
        .unwrap();
        let (core, agent, _) = make_agent(&dir);
        assert!(core.keys().unlock_with_passphrase("correct-passphrase-123"));
        core.open_store(&CancelToken::none()).unwrap();
        agent.shutdown();
        core.shutdown();

        let (core, agent, proc) = make_agent(&dir);
        let mut ui = ClientSession::new(PipeKind::Ui, 1, r"C:\app\BetterRecall.UI.exe");
        assert!(core.keys().needs_passphrase() && core.store().is_none());
        let reply = proc.handle(&mut ui, "unlock correct-passphrase-123", &CancelToken::none());
        let (ok, _, err) = Envelope::parse(&reply.line).unwrap();
        assert!(ok, "{security}: {err:?}");
        assert!(core.store().is_some(), "{security}: the answer came before the store was open");
        agent.shutdown();
        core.shutdown();
    }
}

#[test]
fn amd_driver_state_from_the_worker_shows_only_while_the_setting_is_on() {
    let _why = br_testwhy::why!("documented: status.amdEp reflects cache/amd-ep-status.json only when inference.amdExperimental is enabled (b0b8815, agents.md 2.2, 3.3)");
    let write_status = |home: &std::path::Path, json: &[u8]| {
        let path = br_contracts::DataPaths::amd_ep_status(home);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, json).unwrap();
        path
    };

    let off = TempDir::new("amd-ep-status-off");
    write_status(off.path(), br#"{"state":"downloading"}"#);
    let (_core, agent, _proc) = make_agent(&off);
    assert!(agent.get_status().amd_ep.is_none());
    agent.shutdown();

    let on = TempDir::new("amd-ep-status-on");
    std::fs::write(
        br_contracts::DataPaths::settings_file(on.path()),
        br#"{"inference":{"amdExperimental":true}}"#,
    )
    .unwrap();
    let path = write_status(on.path(), br#"{"state":"downloading"}"#);
    let (_core, agent, _proc) = make_agent(&on);
    let st = agent.get_status().amd_ep.expect("amd status");
    assert_eq!(br_contracts::AMD_EP_DOWNLOADING, st.state);
    write_status(on.path(), br#"{"state":"failed","detail":"WinMLEpEnsureReady 0x80070005"}"#);
    let st = agent.get_status().amd_ep.expect("amd status");
    assert_eq!(br_contracts::AMD_EP_FAILED, st.state);
    assert_eq!(Some("WinMLEpEnsureReady 0x80070005"), st.detail.as_deref());
    std::fs::remove_file(&path).unwrap();
    assert!(agent.get_status().amd_ep.is_none());
    agent.shutdown();
}

#[test]
fn u4_new_work_stays_refused_until_the_update_step_has_ended() {
    let _why = br_testwhy::why!("U4 review 8: the second status tick released the hold on new work while the urgent update still checked its files, so a save could start and be cut off; the hold lasts until the step returns and always ends then, also after an error or a panic");
    let dir = TempDir::new("u4-hold");
    let (core, host, _) = make_agent(&dir);
    let id = std::process::id();
    core.set_pipe_name_override(Some(Arc::new(move |kind, _| format!("br-test-hold-{kind:?}-{id}"))));
    core.start_pipes(host.clone(), Arc::new(NoopEmbedder), Arc::new(NoopThumbs));
    let is_held = || core.is_work_held();
    let out = host.run_update_step(|| {
        assert!(host.hold_work_for_update());
        for _ in 0..4 {
            host.urgent_tick();
        }
        assert!(is_held(), "a tick released it");
        AutoStepOutcome::Failed
    });
    assert_eq!(out, AutoStepOutcome::Failed);
    assert!(!is_held());
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        host.run_update_step(|| {
            assert!(host.hold_work_for_update());
            panic!("expected by the test")
        })
    }));
    assert!(panicked.is_err() && !is_held());
    host.run_update_step(|| {
        assert!(host.hold_work_for_update());
        AutoStepOutcome::Applied
    });
    assert!(is_held(), "Setup works now");
    host.urgent_tick();
    host.urgent_tick();
    assert!(!is_held(), "no Setup runs after all");
    host.shutdown();
    core.shutdown();
}
