// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of RobustnessAndShutdownTests.cs.

use std::time::Duration;

use br_conformance::agent::{UiReply, process};
use br_conformance::agent_harness;
use br_contracts::{AgentStatus, DataPaths, PipeNames};
use br_core::{CancelToken, PipeClient as RawPipe};

#[test]
fn truncated_and_oversized_frames_drop_or_reject_client_and_agent_keeps_serving() {
    let _why = br_testwhy::why!("documented: line pipes enforce 4096 B public and 65536 B UI frame caps and reject truncated/oversized clients while serving others (agents.md 2.2)");
    let Some(h) = agent_harness!(|s| s.ipc.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    let ui = h.ui();
    let none = CancelToken::none();

    let sid = PipeNames::user_sid().expect("user SID");
    let pub_name = PipeNames::public("BetterRecall", &sid, &h.home);

    {
        let truncated = RawPipe::connect_raw(&pub_name, 3000).expect("connect public pipe");
        truncated
            .write_all(b"ping", Some(Duration::from_secs(5)), &none)
            .expect("write truncated frame");
        truncated.close();
    }

    {
        let stalled = RawPipe::connect_raw(&pub_name, 3000).expect("connect public pipe");
        stalled
            .write_all(b"search ", Some(Duration::from_secs(5)), &none)
            .expect("write partial frame");

        let mut healthy = h.wait_for_public_connect(Duration::from_secs(5));
        let r = UiReply::parse(&healthy.request("ping").expect("ping reply"));
        assert!(r.ok, "{:?}", r.error);
        assert_eq!(r.data["pong"].as_bool(), Some(true));
        stalled.close();
    }

    let (raw_ok, _) = ui.raw_open("rawUi", &h.home);
    assert!(raw_ok);
    ui.raw_write("rawUi", b"pin");
    ui.close("rawUi");

    let r = ui.request("ui", "ping");
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data["pong"].as_bool(), Some(true));

    {
        let mut pipe = h.wait_for_public_connect(Duration::from_secs(5));
        let reply = pipe.request(&format!("search {}", "x".repeat(5000)));
        assert_eq!(
            reply.as_deref(),
            Some(r#"{"ok":false,"error":"Line exceeds 4096 bytes."}"#)
        );
        assert_eq!(pipe.read_line(), None);
    }

    {
        let mut pipe = h.wait_for_public_connect(Duration::from_secs(5));
        let r = UiReply::parse(&pipe.request("ping").expect("ping reply"));
        assert!(r.ok, "{:?}", r.error);
        assert_eq!(r.data["pong"].as_bool(), Some(true));
    }

    let (raw_ok2, _) = ui.raw_open("rawUi", &h.home);
    assert!(raw_ok2);
    ui.raw_write("rawUi", format!("search {}\n", "x".repeat(70_000)).as_bytes());
    let (eof1, err_line) = ui.raw_read_line("rawUi");
    assert!(!eof1);
    assert_eq!(
        err_line.as_deref(),
        Some(r#"{"ok":false,"error":"Line exceeds 65536 bytes."}"#)
    );
    let (eof2, _) = ui.raw_read_line("rawUi");
    assert!(eof2);
    ui.close("rawUi");

    let r = ui.request("ui", "ping");
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data["pong"].as_bool(), Some(true));
}

#[test]
fn eight_concurrent_ui_pipe_clients_are_served() {
    let _why = br_testwhy::why!("documented: UI pipe server maintains 8 concurrent pipe instances serving parallel requests (agents.md 2.2)");
    let Some(h) = agent_harness!() else { return };
    let (agent, _) = h.start_and_connect_ui("c0", None);
    h.setup_passphrase_and_wait_store("c0", None);
    let ui = h.ui();

    let names: Vec<String> = (0..8).map(|i| format!("c{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    for name in &names[1..] {
        let (ok, pid, kind) = ui.connect(name, &h.home, 3000);
        assert!(ok, "Client {name} failed to connect: {kind:?}");
        assert_eq!(pid, agent.pid_i32());
    }

    let ping_lines = ui.parallel_request(&names, "ping");
    assert_eq!(ping_lines.len(), 8);
    for line in ping_lines {
        let r = UiReply::parse(&line.expect("ping line"));
        assert!(r.ok, "{:?}", r.error);
        assert_eq!(r.data["pong"].as_bool(), Some(true));
    }

    let status_lines = ui.parallel_request(&names, "status");
    assert_eq!(status_lines.len(), 8);
    for line in status_lines {
        let st: AgentStatus = UiReply::parse(&line.expect("status line")).expect_ok("status");
        assert!(!st.locked);
    }
}

#[test]
fn quit_event_exits_zero_within_10s_stops_worker_child_and_removes_pid_file() {
    let _why = br_testwhy::why!("documented: scoped quit event stops agent within 10 s with exit 0, terminates worker child, and removes agent.pid (agents.md 2.1, 3.2)");
    let Some(h) = agent_harness!() else { return };
    let (agent, _) = h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    h.wait_for_worker_warm("ui", Duration::from_secs(15));

    let workers: Vec<_> = process::direct_children(agent.id())
        .into_iter()
        .filter(|c| c.exe_name.eq_ignore_ascii_case("BetterRecall.Worker.exe"))
        .collect();
    assert_eq!(workers.len(), 1, "{workers:?}");
    let worker = &workers[0];
    assert!(process::is_alive(worker.pid));

    h.ui().close("ui");
    assert!(h.signal_quit_event(None), "Quit event could not be opened.");

    let code = agent.wait_for_exit(Duration::from_secs(10));
    assert_eq!(code, Some(0), "Agent did not exit with 0 within 10 s after quit event.");

    assert!(
        process::wait_for_exit_by_pid(worker.pid, 5000),
        "Worker child process did not exit after agent quit."
    );
    assert!(
        !DataPaths::agent_pid_file(&h.home).exists(),
        "agent.pid was not removed on clean shutdown."
    );

    let (after_ok, _, _) = h.ui().connect("after", &h.home, 300);
    assert!(!after_ok);
}
