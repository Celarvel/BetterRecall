// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of PurgeTests.cs.

use br_conformance::agent_harness;
use br_contracts::{AgentStatus, DataPaths, PurgeConfirmReply, PurgeResult};

#[test]
fn purge_all_on_empty_store_requires_recent_unlock_and_clears_key() {
    let _why = br_testwhy::why!("documented: purge all requires recent unlock, deletes the data key and store on confirm, relocks the agent, and allows fresh setup (agents.md 2.2)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    let ui = h.ui();

    let req = ui.request("ui", "purge all");
    assert!(!req.ok);
    assert_eq!(req.error.as_deref(), Some("Unlock required."));

    h.setup_passphrase_and_wait_store("ui", None);

    let p = ui.request("ui", "purge all");
    assert!(p.ok, "{:?}", p.error);
    assert!(p.data.get("rows").is_none(), "{}", p.data);
    let confirm: PurgeConfirmReply = p.data_as();
    assert!(!confirm.confirm.trim().is_empty());
    assert_eq!(confirm.rows, None);

    let c = ui.request("ui", &format!("purge confirm {}", confirm.confirm));
    assert!(c.ok, "{:?}", c.error);
    assert!(c.data.get("undeleted").is_none(), "{}", c.data);
    let result: PurgeResult = c.data_as();
    assert_eq!(result.purged, 0);
    assert_eq!(result.undeleted, None);

    assert!(!DataPaths::key_file(&h.home).exists());

    let st: AgentStatus = ui.request("ui", "status").expect_ok("status");
    assert!(st.locked);
    assert_eq!(st.unlock_needs.as_deref(), Some("newpassphrase"));
    assert_eq!(st.store.rows, 0);

    h.setup_passphrase_and_wait_store("ui", Some(&format!("{}-new", h.passphrase)));
}

#[test]
fn purge_scoped_on_empty_store_enforces_token_rules_and_argument_errors() {
    let _why = br_testwhy::why!("documented: scoped purge tokens are single-use and bound to the issuing connection, and bad purge args return documented errors (agents.md 2.2)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui1", None);
    h.setup_passphrase_and_wait_store("ui1", None);
    let ui = h.ui();

    let (conn2_ok, _, _) = ui.connect("ui2", &h.home, 1000);
    assert!(conn2_ok);

    let confirm: PurgeConfirmReply = ui.request("ui1", "purge last 60").expect_ok("purge last 60");
    assert_eq!(confirm.rows, Some(0));
    assert!(!confirm.confirm.trim().is_empty());

    let other = ui.request("ui2", &format!("purge confirm {}", confirm.confirm));
    assert!(!other.ok);
    assert_eq!(other.error.as_deref(), Some("Invalid or expired token."));

    let result: PurgeResult = ui
        .request("ui1", &format!("purge confirm {}", confirm.confirm))
        .expect_ok("purge confirm");
    assert_eq!(result.purged, 0);
    assert_eq!(result.undeleted, None);

    let reuse = ui.request("ui1", &format!("purge confirm {}", confirm.confirm));
    assert!(!reuse.ok);
    assert_eq!(reuse.error.as_deref(), Some("Invalid or expired token."));

    let usage = "Usage: purge last <seconds> | purge range <from> <to> | purge app <name> | purge site <host> | purge id <id> | purge all | purge confirm <token>";
    let err = |line: &str| ui.request("ui1", line).error;
    assert_eq!(err("purge").as_deref(), Some(usage));
    assert_eq!(err("purge range bad1 bad2").as_deref(), Some(usage));
    assert_eq!(err("purge last 0").as_deref(), Some("Invalid seconds."));
    assert_eq!(
        err("purge range 2026-11-10T00:00:00Z 2026-11-09T00:00:00Z").as_deref(),
        Some("Invalid from.")
    );
}
