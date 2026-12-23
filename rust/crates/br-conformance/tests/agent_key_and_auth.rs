// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of KeyAndAuthTests.cs.

use br_conformance::agent_harness;
use br_contracts::{AgentStatus, DataPaths, PasswordStatus, UnlockReply};
use serde_json::json;

fn is_throttled(err: Option<&str>) -> bool {
    err.and_then(|e| e.strip_prefix("Too many attempts. Try again in "))
        .and_then(|rest| rest.strip_suffix(" s."))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[test]
fn first_run_status_and_passphrase_setup_validate_and_unlock_store() {
    let _why = br_testwhy::why!("documented: first-run agent starts locked/paused for consent, enforces 8-1024 char passphrase length, and unlocks after passphrase wrap (agents.md 2.2)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    let ui = h.ui();

    let st: AgentStatus = ui.request("ui", "status").expect_ok("status");
    assert!(!st.capturing);
    assert!(st.paused);
    assert_eq!(st.pause_reason.as_deref(), Some("consent"));
    assert!(st.locked);
    assert_eq!(st.unlocked_until, None);
    assert_eq!(st.unlock_needs.as_deref(), Some("newpassphrase"));
    assert_eq!(st.store.rows, 0);
    assert_eq!(st.store.vectors, 0);

    let pw: PasswordStatus = ui.request("ui", "password").expect_ok("password");
    assert!(!pw.set);
    assert_eq!(pw.retry_after_s, 0);

    let s = ui.request("ui", "search acme");
    assert!(!s.ok);
    assert_eq!(s.error.as_deref(), Some("Store is locked."));

    let bad = ui.request("ui", "unlock short");
    assert!(!bad.ok);
    assert_eq!(bad.error.as_deref(), Some("A new passphrase must be 8 to 1024 characters."));

    h.setup_passphrase_and_wait_store("ui", None);

    let after: AgentStatus = ui.request("ui", "status").expect_ok("status after");
    assert!(!after.locked);
    assert!(after.unlocked_until.is_some());
    assert_eq!(after.unlock_needs.as_deref(), Some("none"));
    assert!(DataPaths::key_file(&h.home).is_file());
}

#[test]
fn unlock_password_setup_lock_gate_and_password_unlock() {
    let _why = br_testwhy::why!("documented: unlock password enforces 6-256 chars, lock closes the read gate with Store is locked., and unlock rejects wrong password before opening (agents.md 2.2)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    let ui = h.ui();

    let short = ui.request("ui", &format!("password set {}", json!({"new": "12345"})));
    assert!(!short.ok);
    assert_eq!(short.error.as_deref(), Some("Password must be 6 to 256 characters."));

    h.set_unlock_password("ui", None);

    let pw: PasswordStatus = ui.request("ui", "password").expect_ok("password");
    assert!(pw.set);
    assert_eq!(pw.retry_after_s, 0);
    assert!(DataPaths::unlock_password_file(&h.home).is_file());

    let lock = ui.request("ui", "lock");
    assert!(lock.ok, "{:?}", lock.error);

    let st: AgentStatus = ui.request("ui", "status").expect_ok("status");
    assert!(st.locked);
    assert_eq!(st.unlocked_until, None);
    assert_eq!(st.unlock_needs.as_deref(), Some("password"));

    let s = ui.request("ui", "search acme");
    assert!(!s.ok);
    assert_eq!(s.error.as_deref(), Some("Store is locked."));

    let wrong = ui.request("ui", "unlock wrong-password-1");
    assert!(!wrong.ok);
    assert_eq!(wrong.error.as_deref(), Some("Wrong password."));

    let reply: UnlockReply = ui
        .request("ui", &format!("unlock {}", h.password))
        .expect_ok("unlock");
    assert!(reply.unlocked);
    assert!(reply.until.is_some());

    let st2: AgentStatus = ui.request("ui", "status").expect_ok("status 2");
    assert!(!st2.locked);
    assert_eq!(st2.unlock_needs.as_deref(), Some("none"));
}

#[test]
fn five_wrong_passwords_trigger_throttle_with_retry_counter() {
    let _why = br_testwhy::why!("documented: 5 wrong unlock password attempts trigger 30 s doubling lockout throttling that blocks even the right password while active (agents.md 2.2)");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    h.set_unlock_password("ui", None);
    let ui = h.ui();
    assert!(ui.request("ui", "lock").ok);

    for i in 1..=4 {
        let r = ui.request("ui", &format!("unlock wrong-try-{i}"));
        assert!(!r.ok);
        assert_eq!(r.error.as_deref(), Some("Wrong password."), "try {i}");
    }

    let before: PasswordStatus = ui.request("ui", "password").expect_ok("password before");
    assert_eq!(before.retry_after_s, 0);

    let fifth = ui.request("ui", "unlock wrong-try-5");
    assert!(!fifth.ok);
    assert!(is_throttled(fifth.error.as_deref()), "{:?}", fifth.error);

    let after: PasswordStatus = ui.request("ui", "password").expect_ok("password after");
    assert!((1..=30).contains(&after.retry_after_s), "{}", after.retry_after_s);

    let throttled = ui.request("ui", &format!("unlock {}", h.password));
    assert!(!throttled.ok);
    assert!(is_throttled(throttled.error.as_deref()), "{:?}", throttled.error);
}

#[test]
fn restart_requires_passphrase_and_rejects_wrong_passphrase() {
    let _why = br_testwhy::why!("documented: restarting with passphrase key protection requires the data-key passphrase again and rejects wrong passphrases (agents.md 2.2)");
    let Some(h) = agent_harness!() else { return };
    let (first, _) = h.start_and_connect_ui("ui1", None);
    h.setup_passphrase_and_wait_store("ui1", None);
    h.set_unlock_password("ui1", None);
    h.ui().close("ui1");
    h.quit_agent(&first, None);
    assert!(first.has_exited());

    h.start_and_connect_ui("ui2", None);
    let ui = h.ui();

    let st: AgentStatus = ui.request("ui2", "status").expect_ok("status");
    assert!(st.locked);
    assert_eq!(st.unlock_needs.as_deref(), Some("passphrase"));

    let bad = ui.request("ui2", "unlock wrong-passphrase-attempt");
    assert!(!bad.ok);
    assert_eq!(bad.error.as_deref(), Some("Wrong passphrase."));

    h.setup_passphrase_and_wait_store("ui2", None);
    let st2: AgentStatus = ui.request("ui2", "status").expect_ok("status 2");
    assert!(!st2.locked);
    assert_eq!(st2.unlock_needs.as_deref(), Some("none"));
}

#[test]
fn passphrase_verify_while_unlocked_checks_key_passphrase() {
    let _why = br_testwhy::why!("D3 (agents.md 2.2, 5): passphrase verify must verify the in-memory data-key passphrase while unlocked and reject wrong passphrases");
    let Some(h) = agent_harness!() else { return };
    h.start_and_connect_ui("ui", None);
    h.setup_passphrase_and_wait_store("ui", None);
    let ui = h.ui();

    let bad = ui.request(
        "ui",
        &format!("passphrase verify {}", json!({"passphrase": "not-the-passphrase"})),
    );
    assert!(!bad.ok);
    assert_eq!(bad.error.as_deref(), Some("Wrong passphrase."));

    let good = ui.request(
        "ui",
        &format!("passphrase verify {}", json!({"passphrase": h.passphrase})),
    );
    assert!(good.ok, "{:?}", good.error);
}
