// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Port of UiOnlyVerbsTests.cs.

use std::collections::HashSet;
use std::time::Duration;

use br_conformance::agent::UiReply;
use br_conformance::agent_harness;
use br_contracts::{ModelsList, UpdateStatus, VersionReply};

/// Catalog component ids exposed to the UI (`br-agent` `host/models.rs`, updated for 0.4.6
/// `nsfw-filter` and on-demand `whisper-small` / `whisper-base`).
const EXPECTED_CATALOG_IDS: [&str; 10] = [
    "embeddinggemma-2",
    "nsfw-filter",
    "ocr",
    "ner",
    "siglip2-base",
    "whisper-large-v3-turbo",
    "whisper-small",
    "whisper-base",
    "silero-vad",
    "embeddinggemma-2-lite",
];

#[test]
fn ui_only_verbs_answer_on_ui_pipe_and_are_refused_on_public_pipe() {
    let Some(h) = agent_harness!(|s| s.ipc.enabled = true) else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    let ui = h.ui();

    let mut pipe = h.wait_for_public_connect(Duration::from_secs(5));
    let mut pub_req = |line: &str| UiReply::parse(&pipe.request(line).expect("public reply"));

    // was: ModelsTests.Models_list_returns_all_eight_catalog_ids_on_ui_pipe_and_is_refused_on_public_pipe
    // UI pipe: models list returns all nine catalog ids even on a scratch home with no models installed.
    let list: ModelsList = ui.request("ui", "models list").expect_ok("models list");
    assert_eq!(list.components.len(), EXPECTED_CATALOG_IDS.len(), "{:?}", list.components);
    let ids: HashSet<&str> = list.components.iter().map(|c| c.id.as_str()).collect();
    for id in EXPECTED_CATALOG_IDS {
        assert!(ids.contains(id), "{id} missing from {ids:?}");
    }
    for c in &list.components {
        assert_eq!(c.state, "missing", "{}", c.id);
    }
    assert!(!list.downloading);
    assert!(list.full_bytes > list.minimal_bytes);
    assert!(list.minimal_bytes > 0);
    assert!(list.free_bytes > 0);
    assert!(!list.models_dir.trim().is_empty());

    // Public pipe: models is UI-only and must be refused.
    let r = pub_req("models list");
    assert!(!r.ok);
    assert_eq!(r.error.as_deref(), Some("Unknown command 'models'."));

    // was: UpdateTests.Update_status_returns_default_state_on_ui_pipe_and_is_refused_on_public_pipe
    // UI pipe: update status returns auto=false and the running app version (no network).
    let version: VersionReply = ui.request("ui", "version").expect_ok("version");
    let status: UpdateStatus = ui.request("ui", "update status").expect_ok("update status");
    assert!(!status.auto);
    assert_eq!(status.current_version, version.app);
    assert_eq!(status.state, "idle");
    assert!(!status.available);

    // Public pipe: update is UI-only and must be refused.
    let r = pub_req("update status");
    assert!(!r.ok);
    assert_eq!(r.error.as_deref(), Some("Unknown command 'update'."));
}
