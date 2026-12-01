// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Port of EmptyStoreTests.cs.

use std::time::Duration;

use br_conformance::agent_harness;
use br_contracts::{
    AgentStatus, AuditEntry, CaptureMeta, FacetsReply, HistoryEntry, ItemsReply, ReplayClip, SearchResponse,
};

#[test]
fn empty_store_stats_audit_queries_missing_lookups_and_history() {
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    let ui = h.ui();

    // was: Stats_and_audit_shape_on_empty_store
    let st: AgentStatus = ui.request("ui", "status").expect_ok("status");
    assert_eq!(st.store.rows, 0);
    assert_eq!(st.store.thumb_bytes, 0);
    assert_eq!(st.store.oldest, None);
    assert_eq!(st.store.newest, None);
    assert_eq!(st.store.pending_embeddings, 0);
    assert_eq!(st.store.vectors, 0);
    assert!(st.store.bytes >= 0); // the agent reports 0 right after setup

    let audit: ItemsReply<AuditEntry> = ui.request("ui", "audit 20").expect_ok("audit");
    assert!(!audit.items.is_empty());
    for entry in &audit.items {
        assert!(!entry.pipe.trim().is_empty());
        assert!(!entry.verb.trim().is_empty());
        assert!(entry.client_pid > 0);
    }

    // was: Timeline_facets_and_replay_list_are_empty_on_fresh_store
    let tl: ItemsReply<CaptureMeta> = ui
        .request("ui", "timeline 2020-01-01T00:00:00Z 2030-01-01T00:00:00Z 10")
        .expect_ok("timeline");
    assert!(tl.items.is_empty());

    let facets: FacetsReply = ui.request("ui", "facets").expect_ok("facets");
    assert!(facets.apps.is_empty());
    assert!(facets.sites.is_empty());

    let replays: ItemsReply<ReplayClip> = ui.request("ui", "replay list").expect_ok("replay list");
    assert!(replays.items.is_empty());

    // was: Get_thumb_and_keyframe_missing_id_return_not_found
    for cmd in ["get s_missing", "thumb s_missing", "keyframe s_missing"] {
        let r = ui.request("ui", cmd);
        assert!(!r.ok, "{cmd}");
        assert_eq!(r.error.as_deref(), Some("Not found."), "{cmd}");
    }

    // was: Search_on_empty_store_returns_empty_results_across_modes
    h.wait_for_worker_warm("ui", Duration::from_secs(15));
    for cmd in [
        "search acme",
        r#"search {"q":"acme","limit":10}"#,
        r#"search {"q":"acme","mode":"text"}"#,
        r#"search {"q":"acme","mode":"vector"}"#,
    ] {
        let resp: SearchResponse = ui.request("ui", cmd).expect_ok(cmd);
        assert_eq!(resp.count, 0, "{cmd}");
        assert!(!resp.truncated, "{cmd}");
        assert!(resp.results.is_empty(), "{cmd}");
        assert!(resp.took_ms >= 0, "{cmd}");
        assert_eq!(resp.degraded, None, "{cmd}");
    }

    // was: History_add_list_delete_and_clear_on_empty_store
    let history = |what: &str| -> Vec<HistoryEntry> {
        ui.request("ui", "history")
            .expect_ok::<ItemsReply<HistoryEntry>>(what)
            .items
    };
    assert!(history("history 0").is_empty());

    assert!(ui.request("ui", "history add acme invoice").ok);
    let items = history("history 1");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].q, "acme invoice");

    assert!(ui.request("ui", "history delete acme invoice").ok);
    assert!(history("history 2").is_empty());

    assert!(ui.request("ui", "history add standup").ok);
    assert!(ui.request("ui", "history clear").ok);
    assert!(history("history 3").is_empty());
}
