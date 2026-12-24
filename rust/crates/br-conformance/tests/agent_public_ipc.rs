// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of PublicIpcTests.cs.

use std::time::Duration;

use br_conformance::agent::{AgentHarness, PipeClient, PipeConnectResult, UiReply};
use br_conformance::agent_harness;
use br_contracts::{AgentStatus, SearchResponse};
use serde_json::json;

const PUB_WAIT: Duration = Duration::from_secs(5);

fn pub_req(pipe: &mut PipeClient, line: &str) -> UiReply {
    UiReply::parse(&pipe.request(line).unwrap_or_else(|| panic!("EOF on public pipe for '{line}'")))
}

fn ui_status(h: &AgentHarness) -> AgentStatus {
    h.ui().request("ui", "status").expect_ok("status")
}

const READS: [&str; 4] = [
    r#"search {"q":"acme","mode":"text"}"#,
    "latest",
    "get nope",
    "subscribe captures",
];

fn assert_refused(pipe: &mut PipeClient, line: &str, code: &str) {
    let reply = pub_req(pipe, line);
    assert!(!reply.ok, "{line}");
    assert_eq!(reply.error.as_deref(), Some(code), "{line}");
    assert!(reply.data.is_null(), "{line}: {}", reply.data);
}

#[test]
fn public_pipe_is_off_by_default_and_toggles_live_via_settings() {
    let _why = br_testwhy::why!("documented: public pipe is off by default (CLI exit 3), toggles live via ipc.enabled, and exposes only enabled verbs in help (agents.md 2.2, 3.7)");
    let Some(h) = agent_harness!() else { return };
    let (agent, _) = h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);

    let (off_res, off_client) = h.connect_public(300, "BetterRecall", None);
    drop(off_client);
    assert_eq!(off_res, PipeConnectResult::NotRunning);

    let (cli_off_exit, cli_off_out, _) = h.run_cli(&["ipc", "ping"]);
    assert_eq!(cli_off_exit, 3, "{cli_off_out}");
    assert!(cli_off_out.contains("Scripts (IPC) are off"), "{cli_off_out}");

    assert!(h.ui().request("ui", r#"settings set {"ipc":{"enabled":true}}"#).ok);
    {
        let mut pipe = h.wait_for_public_connect(PUB_WAIT);
        assert_eq!(pipe.server_pid(), agent.pid_i32());
        let ping = pub_req(&mut pipe, "ping");
        assert!(ping.ok);
        assert_eq!(ping.data["pong"].as_bool(), Some(true));

        let ver = pub_req(&mut pipe, "version");
        assert!(ver.ok);
        assert_eq!(ver.data["protocol"].as_i64(), Some(1));

        let help = pub_req(&mut pipe, "help");
        assert!(help.ok);
        let verbs: Vec<&str> = help.data["verbs"]
            .as_array()
            .expect("verbs array")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(verbs.contains(&"ping"), "{verbs:?}");
        assert!(verbs.contains(&"search"), "{verbs:?}");
        assert!(!verbs.contains(&"pause"), "{verbs:?}");
        assert!(!verbs.contains(&"thumb"), "{verbs:?}");
        assert!(!verbs.contains(&"purge"), "{verbs:?}");
    }

    assert!(h.ui().request("ui", r#"settings set {"ipc":{"enabled":false}}"#).ok);
    h.wait_for_public_closed(PUB_WAIT);
}

#[test]
fn public_pipe_allow_clients_filters_connecting_executables() {
    let _why = br_testwhy::why!("documented: ipc.allowClients enforces executable allow-listing live on the public pipe, returning Client not allowed. for others (agents.md 2.2)");
    let Some(h) = agent_harness!(|s| s.ipc.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);

    assert!(
        h.ui()
            .request("ui", r#"settings set {"ipc":{"allowClients":["C:\\Tools\\other.exe"]}}"#)
            .ok
    );

    {
        let mut blocked = h.wait_for_public_connect(PUB_WAIT);
        assert_eq!(
            blocked.read_line().as_deref(),
            Some(r#"{"ok":false,"error":"Client not allowed."}"#)
        );
        assert_eq!(blocked.read_line(), None);
    }

    let me = std::env::current_exe().expect("own exe");
    let body = json!({"ipc": {"allowClients": [me.to_string_lossy()]}});
    assert!(h.ui().request("ui", &format!("settings set {body}")).ok);

    let mut allowed = h.wait_for_public_connect(PUB_WAIT);
    let r = pub_req(&mut allowed, "ping");
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data["pong"].as_bool(), Some(true));
}

#[test]
fn public_pipe_work_while_locked_refuses_after_user_lock() {
    let _why = br_testwhy::why!("Fc1 (7957487): public pipe enforces ipc.workWhileLocked and still refuses reads after user lock even when ipc.workWhileLocked is on (agents.md 2.2)");
    let Some(h) = agent_harness!(|s| s.ipc.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    h.set_unlock_password("ui", None);
    let ui = h.ui();
    assert!(ui.request("ui", "lock").ok);

    let mut pipe = h.wait_for_public_connect(PUB_WAIT);

    let s = pub_req(&mut pipe, "search acme");
    assert!(!s.ok);
    assert_eq!(s.error.as_deref(), Some("Store is locked."));

    let g = pub_req(&mut pipe, "get s_missing");
    assert!(!g.ok);
    assert_eq!(g.error.as_deref(), Some("Store is locked."));

    let st = pub_req(&mut pipe, "status");
    assert!(st.ok);
    assert!(st.data.get("unlockNeeds").is_none(), "{}", st.data);
    let st: AgentStatus = st.data_as();
    assert!(st.locked);
    assert_eq!(st.store.rows, 0);

    assert!(ui.request("ui", &format!("unlock {}", h.password)).ok);
    assert!(ui.request("ui", r#"settings set {"ipc":{"workWhileLocked":true}}"#).ok);
    assert_refused(&mut pipe, r#"search {"q":"acme","mode":"text"}"#, "approval_pending");
    h.allow_waiting_reader("ui", false);
    let r = pub_req(&mut pipe, r#"search {"q":"acme","mode":"text"}"#);
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data_as::<SearchResponse>().count, 0);

    assert!(ui.request("ui", "lock").ok);
    assert_eq!(
        ui.request("ui", r#"search {"q":"acme","mode":"text"}"#).error.as_deref(),
        Some("Store is locked.")
    );
    let r = pub_req(&mut pipe, r#"search {"q":"acme","mode":"text"}"#);
    assert_eq!(r.error.as_deref(), Some("Store is locked."));
}

#[test]
fn public_pipe_verb_table_and_documented_errors() {
    let _why = br_testwhy::why!("documented: public pipe returns documented errors for unknown verbs, disabled allowControl/allowPurge/allowThumbnails, and invalid args (agents.md 2.2)");
    let Some(h) = agent_harness!(|s| s.ipc.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);

    h.set_unlock_password("ui", None);

    let mut pipe = h.wait_for_public_connect(PUB_WAIT);
    let mut err = |line: &str| pub_req(&mut pipe, line).error;

    assert_eq!(err("frobnicate now").as_deref(), Some("Unknown command 'frobnicate'."));
    assert_eq!(err("settings get").as_deref(), Some("Unknown command 'settings'."));
    assert_eq!(err("").as_deref(), Some("Unknown command ''."));

    assert_eq!(err("pause").as_deref(), Some("Control is off (config ipc.allowControl)."));
    assert_eq!(err("resume").as_deref(), Some("Control is off (config ipc.allowControl)."));
    assert_eq!(err("thumb s_1").as_deref(), Some("Thumbnails are off (config ipc.allowThumbnails)."));
    assert_eq!(err("purge last 60").as_deref(), Some("Control is off (config ipc.allowControl)."));

    assert!(h.ui().request("ui", r#"settings set {"ipc":{"allowControl":true}}"#).ok);
    assert_eq!(err("purge last 60").as_deref(), Some("Purge is off (config ipc.allowPurge)."));

    assert_eq!(err("search").as_deref(), Some("Usage: search <text> | search <json>"));
    assert_eq!(err("search {bad json").as_deref(), Some("Invalid JSON."));
    assert_eq!(err(r#"search {"limit":3}"#).as_deref(), Some("Invalid q."));
    assert_eq!(err(r#"search {"q":"x","limit":0}"#).as_deref(), Some("Invalid limit."));
    assert_eq!(err(r#"search {"q":"x","kind":["video"]}"#).as_deref(), Some("Invalid kind."));
    assert_eq!(err(r#"search {"q":"x","mode":"fuzzy"}"#).as_deref(), Some("Invalid mode."));
    assert_eq!(err("get").as_deref(), Some("Usage: get <id>"));
    assert_eq!(err("subscribe everything").as_deref(), Some("Usage: subscribe [captures]"));

    for line in READS {
        assert_refused(&mut pipe, line, "approval_pending");
    }
    h.allow_waiting_reader("ui", false);
    assert_eq!(pub_req(&mut pipe, "get nope").error.as_deref(), Some("Not found."));
    let found = pub_req(&mut pipe, READS[0]);
    assert!(found.ok, "{:?}", found.error);

    let key = h.read_access("ui")["allowed"][0]["key"].as_str().expect("key of the allowed program").to_string();
    let blocked = h.ui().request("ui", &format!("read-access block {key}"));
    assert!(blocked.ok, "{:?}", blocked.error);
    assert_eq!(blocked.data["allowed"].as_array().map(Vec::len), Some(0), "{}", blocked.data);
    for line in READS {
        assert_refused(&mut pipe, line, "approval_blocked");
    }
    assert!(pub_req(&mut pipe, "ping").ok, "only the history is closed to it");
}

#[test]
fn public_pipe_resume_clears_only_ipc_pause() {
    let _why = br_testwhy::why!("D5 (agents.md 2.2): public pipe resume clears only an IPC pause and must never clear a user pause");
    let Some(h) = agent_harness!(|s| {
        s.ipc.enabled = true;
        s.ipc.allow_control = true;
    }) else {
        return;
    };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);

    let mut pipe = h.wait_for_public_connect(PUB_WAIT);

    assert!(pub_req(&mut pipe, "pause").ok);
    assert!(ui_status(&h).user_paused);
    assert!(pub_req(&mut pipe, "resume").ok);
    assert!(!ui_status(&h).user_paused);

    assert!(h.ui().request("ui", "pause").ok);
    assert!(pub_req(&mut pipe, "pause").ok);
    assert!(ui_status(&h).user_paused);

    assert!(pub_req(&mut pipe, "resume").ok);
    assert!(ui_status(&h).user_paused);

    assert!(h.ui().request("ui", "resume").ok);
    assert!(!ui_status(&h).user_paused);
}

#[test]
fn cli_executes_public_ipc_commands_against_running_agent() {
    let _why = br_testwhy::why!("documented: betterrecall.exe CLI connects to the verified public pipe and executes ipc ping and ipc search with exit 0 (agents.md 3.7)");
    let Some(h) = agent_harness!(|s| {
        s.ipc.enabled = true;
        s.ipc.work_while_locked = true;
    }) else {
        return;
    };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);

    let (ping_exit, ping_out, ping_err) = h.run_cli(&["ipc", "ping"]);
    assert_eq!(ping_exit, 0, "{ping_out}{ping_err}");
    let ping = UiReply::parse(ping_out.trim());
    assert!(ping.ok);
    assert_eq!(ping.data["pong"].as_bool(), Some(true));

    h.set_unlock_password("ui", None);
    let (search_exit, search_out, search_err) = std::thread::scope(|s| {
        let cli = s.spawn(|| h.run_cli(&["ipc", "search", r#"{"q":"acme","mode":"text"}"#]));
        h.wait_for_read_question("ui", false);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!cli.is_finished(), "the command line waits for the user");
        h.allow_waiting_reader("ui", false);
        cli.join().expect("command line run")
    });
    assert_eq!(search_exit, 0, "{search_out}{search_err}");
    assert!(search_err.contains("BetterRecall is asking you"), "{search_err}");
    let search = UiReply::parse(search_out.trim());
    assert!(search.ok);
    assert_eq!(search.data_as::<SearchResponse>().count, 0);
}
