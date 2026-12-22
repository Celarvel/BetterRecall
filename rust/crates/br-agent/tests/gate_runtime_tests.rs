// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate runtime against a real store: outside messages while locked, file triggers.

mod common;

use std::fs;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use br_agent::host::gate::RuleSet;
use br_agent::host::gate::shots::{ERR_SHOT_BLOCKED, ERR_SHOTS_OFF};
use br_agent::host::gate_host::{GateRuntime, ShotHooks, WaitReason};
use br_contracts::{CoreHostOptions, DataPaths};
use br_core::{CancelToken, CoreHost, GateCall, GateSource};
use common::{TempDir, until};
use serde_json::json;

static ONE_RUNTIME: Mutex<()> = Mutex::new(());

struct Rig {
    rt: Arc<GateRuntime>,
    core: Arc<CoreHost>,
    notes: Arc<Mutex<Vec<String>>>,
    dir: TempDir,
    _one: MutexGuard<'static, ()>,
}

impl Rig {
    fn new(rules: &str) -> Rig {
        let one = ONE_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
        let dir = TempDir::new("gate-rt");
        let watched = dir.path().join("watched");
        fs::create_dir_all(&watched).unwrap();
        let settings = json!({
            "security": { "keyProtection": "dpapi" },
            "gate": { "enabled": true, "watchFolders": [watched.to_string_lossy()] },
        });
        fs::write(DataPaths::settings_file(dir.path()), settings.to_string()).unwrap();
        let core = CoreHost::create_with_hello_probe(
            CoreHostOptions { home: dir.path().to_path_buf(), install_dir: dir.path().to_path_buf() },
            false,
        );
        core.open_store(&CancelToken::none()).unwrap();
        let notes = Arc::new(Mutex::new(Vec::new()));
        let sink = notes.clone();
        let rt = GateRuntime::new(
            core.clone(),
            Arc::new(move |_: &str, text: &str| sink.lock().unwrap().push(text.to_string())),
            ShotHooks {
                take: Arc::new(|_, _, _| Err(ERR_SHOTS_OFF.to_string())),
                confirm: Arc::new(|_, _, _, _| Err(ERR_SHOT_BLOCKED.to_string())),
            },
        );
        rt.set_enabled(true);
        rt.start();
        let folder = watched.to_string_lossy().replace('\\', "\\\\");
        let toml = format!("version = 1\n{}", rules.replace("@DIR@", &folder));
        rt.call(GateCall::Set { toml, base: None, presence_ok: true }, true).unwrap();
        rt.update_lock(false, false, true);
        Rig { rt, core, notes, dir, _one: one }
    }

    fn saw(&self, text: &str) -> bool {
        self.notes.lock().unwrap().iter().any(|n| n == text)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.rt.stop();
        self.core.shutdown();
    }
}

#[test]
fn an_outside_message_for_a_held_rule_is_answered_at_once() {
    let _why = br_testwhy::why!("s20 E5: gate emit while BetterRecall is locked held the runtime lock while the engine thread waited for the same lock in on_missed, so both sides stalled for 5 s and the caller got 'gate engine did not respond'; Emit clones the engine and releases the lock first");
    let rig = Rig::new("[[rule]]\nname = \"hears\"\ntrigger = { message = { name = \"m\", from = \"outside\" } }\nstep = [{ notify = { text = \"ran\" } }]\n");
    rig.rt.set_wait_reason(WaitReason::UserLock);
    rig.rt.update_lock(false, true, false);
    let started = Instant::now();
    let reply = rig.rt.call(
        GateCall::Emit { message: "m".to_string(), source: GateSource::Outside, payload: Some(json!({ "a": 1 })) },
        false,
    );
    assert_eq!(reply.unwrap(), r#"{"heard":1}"#);
    assert!(started.elapsed() < Duration::from_secs(3), "took {:?}", started.elapsed());
    rig.rt.update_lock(false, false, false);
    assert!(until(|| rig.saw("ran"), Duration::from_secs(10)), "the held run starts at unlock");
}

#[test]
fn file_triggers_fire_from_the_watch_thread() {
    let _why = br_testwhy::why!("s20 E8: file triggers listed folders on the 1 s status timer, so a network folder that did not answer held up lock and pause; the tick only wakes the rules folder watch thread, which does the listing");
    let rig = Rig::new("[[rule]]\nname = \"files\"\non_busy = \"queue\"\ntrigger = { file = { folder = \"@DIR@\" } }\nstep = [{ notify = { text = \"{{ payload.event }} {{ payload.name }}\" } }]\n");
    let file = rig.dir.path().join("watched").join("a.txt");
    let tick = |text: &str| {
        until(
            || {
                rig.rt.file_tick();
                rig.saw(text)
            },
            Duration::from_secs(15),
        )
    };
    assert!(!tick_for(&rig, Duration::from_millis(2_500)), "the first listing is only the starting point");
    fs::write(&file, "x").unwrap();
    assert!(tick("created a.txt"));
    fs::remove_file(&file).unwrap();
    assert!(tick("deleted a.txt"));
}

fn tick_for(rig: &Rig, d: Duration) -> bool {
    until(
        || {
            rig.rt.file_tick();
            !rig.notes.lock().unwrap().is_empty()
        },
        d,
    )
}

#[test]
fn rules_with_any_printable_name_can_be_switched_and_changed() {
    let _why = br_testwhy::why!("s20 E14: a rule named with brackets, non-ASCII letters or spaces around it was saved but could not be found by name later; names are compared trimmed, new names must be printable text up to 128 bytes, and files with older names still load");
    let rule = |name: &str, extra: &str| {
        format!("[[rule]]\nname = {}\n{extra}trigger = {{ manual = true }}\nstep = [{{ notify = {{ text = \"ran\" }} }}]\n", json!(name))
    };
    let rig = Rig::new(&format!("{}{}", rule("Đóng cửa (tối)", ""), rule(" padded ", "")));
    for name in ["Đóng cửa (tối)", "padded"] {
        let call = GateCall::Enable { rule: name.to_string(), on: false, presence_ok: true };
        rig.rt.call(call, true).unwrap();
        let text = rig.rt.call(GateCall::GetRule { rule: name.to_string() }, true).unwrap();
        assert!(text.contains("enabled = false"), "{text}");
    }
    let set = |toml: String| rig.rt.call(GateCall::SetRule { toml, presence_ok: true, dry: false }, true);
    let reply = set(rule("padded", "enabled = true\n")).unwrap();
    assert!(reply.contains(r#""added":false"#), "{reply}");
    for bad in ["two\nlines".to_string(), "x".repeat(129)] {
        let err = set(rule(&bad, "")).unwrap_err().to_string();
        assert!(err.contains("up to 128 bytes"), "{err}");
        assert!(RuleSet::parse(&format!("version = 1\n{}", rule(&bad, ""))).is_ok());
    }
}

#[test]
fn a_direct_edit_does_not_undo_changes_made_meanwhile() {
    let _why = br_testwhy::why!("s21 D6: applying a direct edit switched a rule on again that was switched off elsewhere after the edit began, without a word; the first apply is refused like an editor save, the next one replaces the rules");
    let rig = Rig::new("[[rule]]\nname = \"a\"\ntrigger = { manual = true }\nstep = []\n");
    let begun: serde_json::Value = serde_json::from_str(&rig.rt.call(GateCall::EditBegin, true).unwrap()).unwrap();
    let apply = || rig.rt.call(GateCall::EditApply { nonce: begun["nonce"].as_str().unwrap().to_string(), presence_ok: true }, true);
    rig.rt.call(GateCall::Enable { rule: "a".to_string(), on: false, presence_ok: true }, true).unwrap();
    assert_eq!(apply().unwrap_err().to_string(), br_core::ERR_RULES_CHANGED);
    assert!(rig.rt.call(GateCall::Get, true).unwrap().contains("enabled = false"));
    apply().unwrap();
    assert!(!rig.rt.call(GateCall::Get, true).unwrap().contains("enabled = false"));
}

#[test]
fn files_that_came_while_a_rule_was_off_do_not_start_it() {
    let _why = br_testwhy::why!("s21 D11: with another file rule still on, the file list of a switched off rule's folder was kept, so switching it on again ran it for every file that came meanwhile; lists of folders no rule uses are dropped");
    let rule = |name: &str| format!("[[rule]]\nname = \"{name}\"\non_busy = \"queue\"\ntrigger = {{ file = {{ folder = \"@DIR@\\\\{name}\" }} }}\nstep = [{{ notify = {{ text = \"{{{{ payload.name }}}}\" }} }}]\n");
    let rig = Rig::new(&format!("{}{}", rule("one"), rule("two")));
    let watched = rig.dir.path().join("watched");
    for d in ["one", "two"] {
        fs::create_dir_all(watched.join(d)).unwrap();
    }
    let tick = |ms: u64| {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            rig.rt.file_tick();
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let enable = |on: bool| rig.rt.call(GateCall::Enable { rule: "one".to_string(), on, presence_ok: true }, true).unwrap();
    tick(2_500);
    enable(false);
    fs::write(watched.join("one").join("old.txt"), "x").unwrap();
    tick(2_500);
    enable(true);
    tick(2_500);
    fs::write(watched.join("one").join("new.txt"), "x").unwrap();
    tick(2_500);
    assert!(until(|| rig.saw("new.txt"), Duration::from_secs(5)));
    assert!(!rig.saw("old.txt"));
}
