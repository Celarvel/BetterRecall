// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of StartupTests.cs.

use std::path::Path;
use std::time::Duration;

use br_conformance::agent::{PipeClient, PipeConnectResult};
use br_conformance::agent_harness;
use br_contracts::{DataPaths, PipeNames, VersionReply};

fn pid_in_file(home: &Path) -> i32 {
    std::fs::read_to_string(DataPaths::agent_pid_file(home))
        .expect("read agent.pid")
        .trim()
        .parse()
        .expect("agent.pid holds a number")
}

fn starts_with_semver(v: &str) -> bool {
    let mut parts = v.splitn(3, '.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (Some(a), Some(b), Some(rest)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let c: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits(a) && digits(b) && !c.is_empty()
}

#[test]
fn starts_writes_pid_serves_ping_and_version_and_rejects_second_agent_on_same_home() {
    let _why = br_testwhy::why!("documented: one agent per home writes agent.pid, serves ping/version protocol 1, and a second launch on the same home exits 0 cleanly (agents.md 1, 2.2)");
    let Some(h) = agent_harness!() else { return };
    let (agent, server_pid) = h.start_and_connect_ui("ui", None);
    let ui = h.ui();

    assert_eq!(server_pid, agent.pid_i32());
    assert!(DataPaths::agent_pid_file(&h.home).is_file(), "agent.pid was not created.");
    assert_eq!(pid_in_file(&h.home), agent.pid_i32());

    let ping = ui.request("ui", "ping");
    assert!(ping.ok, "{:?}", ping.error);
    assert_eq!(ping.data["pong"].as_bool(), Some(true));

    let version: VersionReply = ui.request("ui", "version").expect_ok("version");
    assert_eq!(version.protocol, 1);
    assert!(starts_with_semver(&version.app), "{}", version.app);

    let second = h.start_agent(None, &[]);
    assert_eq!(second.wait_for_exit(Duration::from_secs(10)), Some(0));
    assert!(!agent.has_exited());

    assert_eq!(pid_in_file(&h.home), agent.pid_i32());
    let after = ui.request("ui", "ping");
    assert!(after.ok, "{:?}", after.error);
    assert_eq!(after.data["pong"].as_bool(), Some(true));
}

#[test]
fn two_agents_on_different_homes_run_side_by_side() {
    let _why = br_testwhy::why!("documented: BETTERRECALL_HOME scopes mutexes, pipes, and agent.pid so two agents on distinct homes run side by side (agents.md 2.1, 2.4)");
    let Some(h) = agent_harness!() else { return };
    let home2 = h.new_extra_home(|_| {});

    let (agent1, pid1) = h.start_and_connect_ui("ui1", Some(&h.home));
    let (agent2, pid2) = h.start_and_connect_ui("ui2", Some(&home2));

    assert_ne!(agent1.id(), agent2.id());
    assert_eq!(agent1.pid_i32(), pid1);
    assert_eq!(agent2.pid_i32(), pid2);
    assert_eq!(pid_in_file(&h.home), agent1.pid_i32());
    assert_eq!(pid_in_file(&home2), agent2.pid_i32());

    let r1 = h.ui().request("ui1", "ping");
    let r2 = h.ui().request("ui2", "ping");
    assert!(r1.ok, "{:?}", r1.error);
    assert!(r2.ok, "{:?}", r2.error);
    assert_eq!(r1.data["pong"].as_bool(), Some(true));
    assert_eq!(r2.data["pong"].as_bool(), Some(true));
}

#[test]
fn untrusted_client_is_rejected_on_ui_and_mcp_pipes() {
    let _why = br_testwhy::why!("documented: UI and MCP pipes reject any client whose executable path is not the installed UI or MCP binary with Client not allowed. (agents.md 2.1, 2.2)");
    let Some(h) = agent_harness!(|s| s.mcp.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);

    let sid = PipeNames::user_sid().expect("user SID");
    let agent_exe = h.install().agent_exe();
    for pipe in [PipeNames::ui(&sid, &h.home), PipeNames::mcp(&sid, &h.home)] {
        let (res, client) = PipeClient::connect(&pipe, &agent_exe, 3000);
        assert_eq!(res, PipeConnectResult::Ok, "{pipe}");
        let mut client = client.expect("client");
        assert_eq!(
            client.read_line().as_deref(),
            Some(r#"{"ok":false,"error":"Client not allowed."}"#),
            "{pipe}"
        );
        assert_eq!(client.read_line(), None, "{pipe}");
    }
}
