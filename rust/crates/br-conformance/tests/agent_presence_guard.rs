// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Black-box checks of the presence guard on weakening settings and of OS Integrity changes while locked.

use std::time::Duration;

use br_conformance::agent::{PipeClient, UiReply};
use br_conformance::agent_harness;

fn pub_req(pipe: &mut PipeClient, line: &str) -> UiReply {
    UiReply::parse(&pipe.request(line).unwrap_or_else(|| panic!("EOF on public pipe for '{line}'")))
}

#[test]
fn os_integrity_changes_are_refused_while_locked() {
    let _why = br_testwhy::why!("F-9 (55b29ef): os-integrity ignore and ignore-all verbs must be refused with Store is locked. while the gate is closed (agents.md 2.2)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    let ui = h.ui();
    let r = ui.request("ui", "os-integrity ignore-all");
    assert!(!r.ok);
    assert_eq!(r.error.as_deref(), Some("Store is locked."));
    let r = ui.request("ui", "os-integrity ignore smb1 abc");
    assert!(!r.ok);
    assert_eq!(r.error.as_deref(), Some("Store is locked."));
}

#[test]
fn weakening_setting_needs_fresh_presence_and_confirm_presence_lifts_it() {
    let _why = br_testwhy::why!("F-9 (55b29ef): weakening guarded privacy settings requires fresh presence (<60 s), lifted only by UI-pipe confirm-presence (agents.md 2.2)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    h.set_unlock_password("ui", None);
    let ui = h.ui();

    std::thread::sleep(Duration::from_secs(62));

    let r = ui.request("ui", r#"settings set {"ipc":{"enabled":true}}"#);
    assert!(!r.ok);
    let err = r.error.unwrap_or_default();
    assert!(err.starts_with("Presence confirmation required."), "{err}");
    assert!(err.contains("ipc.enabled"), "{err}");

    let wrong = ui.request("ui", "confirm-presence not-the-password");
    assert!(!wrong.ok);
    assert_eq!(wrong.error.as_deref(), Some("Wrong password."));

    let ok = ui.request("ui", &format!("confirm-presence {}", h.password));
    assert!(ok.ok, "{:?}", ok.error);

    let r = ui.request("ui", r#"settings set {"ipc":{"enabled":true}}"#);
    assert!(r.ok, "{:?}", r.error);

    let mut pipe = h.wait_for_public_connect(Duration::from_secs(5));
    let refused = pub_req(&mut pipe, &format!("confirm-presence {}", h.password));
    assert!(!refused.ok);
    assert_eq!(refused.error.as_deref(), Some("Unknown command 'confirm-presence'."));
}
