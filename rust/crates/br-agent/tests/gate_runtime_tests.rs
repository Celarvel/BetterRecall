// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate runtime against a real store: outside messages while locked, file triggers.

mod common;

use std::fs;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use br_agent::host::gate::{GateEvent, RuleSet};
use br_agent::host::gate::shots::{ERR_SHOT_BLOCKED, ERR_SHOTS_OFF};
use br_agent::host::gate_host::{GateRuntime, ShotHooks, WaitReason};
use br_contracts::{CaptureKind, CaptureMeta, CoreHostOptions, DataPaths, PurgeNotice};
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

fn seen(id: &str, text: &str) -> GateEvent {
    GateEvent::Capture {
        id: id.to_string(),
        ts: 1_000,
        kind: "screen".to_string(),
        app: "notes.exe".to_string(),
        title: Some(text.to_string()),
        text: Some(text.to_string()),
        entities: Vec::new(),
    }
}

fn send_outside(rig: &Rig) {
    let call = GateCall::Emit { message: "m".to_string(), source: GateSource::Outside, payload: Some(json!("SECRET")) };
    rig.rt.call(call, true).unwrap();
}

const HELD_RULES: &str = r#"
[[rule]]
name = "waits"
debounce = "1s"
trigger = { capture = true }
step = [{ notify = { text = "waits {{ payload.text }}" } }]

[[rule]]
name = "sleeps"
max_running = 4
trigger = { capture = true }
step = [{ sleep = "1s" }, { notify = { text = "sleeps {{ payload.text }}" } }]

[[rule]]
name = "branch"
max_running = 4
trigger = { capture = true }
step = [{ parallel = [[{ sleep = "1s" }, { notify = { text = "branch {{ payload.text }}" } }]] }]

[[rule]]
name = "clean"
trigger = { active = true }
step = [{ sleep = "1s" }, { notify = { text = "clean" } }]

[[rule]]
name = "outside"
trigger = { message = { name = "m", from = "outside" } }
step = [{ sleep = "1s" }, { notify = { text = "outside" } }]

[[rule]]
name = "at-lock"
trigger = { locked = true }
step = [{ notify = { text = "at-lock" } }]
"#;

#[test]
fn panic_drops_every_waiting_run_with_captured_data() {
    let _why = br_testwhy::why!("s21 D1: panic only cleared queued and held triggers, so a rule in its debounce time or in a sleep step ran after the unlock with screen text from before the panic; those go too, runs without captured data stay");
    let rig = Rig::new(HELD_RULES);
    rig.rt.event(seen("c1", "SECRET"));
    rig.rt.event(GateEvent::Active);
    send_outside(&rig);
    std::thread::sleep(Duration::from_millis(300));
    rig.rt.on_panic();
    let late = CaptureMeta {
        id: "c2".to_string(),
        ts: chrono::Utc::now() - chrono::Duration::seconds(5),
        kind: CaptureKind::Screen,
        app: "notes.exe".to_string(),
        title: "SECRET late".to_string(),
        monitor: 0,
        duration_ms: 0,
        has_thumb: false,
        embedded: false,
        site: String::new(),
        replay_id: None,
        replay_offset_ms: None,
    };
    rig.rt.capture_event(&late);
    std::thread::sleep(Duration::from_millis(200));
    rig.rt.update_lock(false, false, true);
    assert!(until(|| rig.saw("clean") && rig.saw("at-lock"), Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(1_500));
    let notes = rig.notes.lock().unwrap().clone();
    assert!(!notes.iter().any(|n| n.contains("SECRET") || n == "outside"), "{notes:?}");
}

#[test]
fn purge_drops_waiting_runs_of_deleted_captures_only() {
    let _why = br_testwhy::why!("s21 D1: a purge left the text of deleted captures in rules that wait in a debounce or sleep step; runs of deleted captures go, and on a purge by the user also runs whose outside data has no known source, others stay");
    let notice = |reason: &str| PurgeNotice {
        reason: reason.to_string(),
        ids: vec!["gone".to_string()],
        from: None,
        to: None,
        newest: None,
        scope: None,
    };
    for (reason, outside_stays) in [("purge", false), ("retention", true)] {
        let rig = Rig::new(HELD_RULES);
        rig.rt.event(seen("kept", "KEPT"));
        rig.rt.event(seen("gone", "GONE"));
        rig.rt.event(GateEvent::Active);
        send_outside(&rig);
        std::thread::sleep(Duration::from_millis(300));
        rig.rt.on_purged(&notice(reason));
        assert!(until(|| rig.saw("clean") && rig.saw("sleeps KEPT") && rig.saw("branch KEPT"), Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(1_000));
        let notes = rig.notes.lock().unwrap().clone();
        assert!(!notes.iter().any(|n| n.contains("GONE")), "{reason}: {notes:?}");
        assert_eq!(notes.iter().any(|n| n == "outside"), outside_stays, "{reason}: {notes:?}");
    }
}

const TWO_RULES: &str = "[[rule]]\nname = \"a\"\ntrigger = { manual = true }\nstep = []\n[[rule]]\nname = \"b\"\ntrigger = { manual = true }\nstep = []\n";

#[test]
fn own_saves_are_never_taken_for_outside_changes() {
    let _why = br_testwhy::why!("s21 D5: the watcher compared the file it had read before a save with the hash of that save, so two rules switched shortly after each other gave a false 'changed outside BetterRecall' notice and could put the old rules back; reading, comparing and saving share one mutex");
    let rig = Rig::new(TWO_RULES);
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Acquire) {
                    rig.rt.check_rules_file();
                }
            });
        }
        for i in 0..150 {
            let call = GateCall::Enable { rule: "a".to_string(), on: i % 2 == 1, presence_ok: true };
            rig.rt.call(call, true).unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Release);
    });
    let notes = rig.notes.lock().unwrap().clone();
    assert!(notes.is_empty(), "{} notices", notes.len());
    fs::write(DataPaths::gate_rules_file(rig.dir.path()), "# planted\n").unwrap();
    rig.rt.check_rules_file();
    assert!(rig.notes.lock().unwrap().iter().any(|n| n.contains("was changed outside BetterRecall")));
}

#[test]
fn rule_changes_at_the_same_moment_are_all_kept() {
    let _why = br_testwhy::why!("s21 D12: the window and MCP changing rules at the same moment both started from the same text, so the later save undid the other one or failed on the file; reading and saving are one step under a mutex");
    let rig = Rig::new(TWO_RULES);
    std::thread::scope(|s| {
        for t in 0..4 {
            let rt = &rig.rt;
            s.spawn(move || {
                for i in 0..5 {
                    let toml = format!("[[rule]]\nname = \"r{t}-{i}\"\ntrigger = {{ manual = true }}\nstep = []\n");
                    rt.call(GateCall::SetRule { toml, presence_ok: true, dry: false }, true).unwrap();
                }
            });
        }
    });
    let text = rig.rt.call(GateCall::Get, true).unwrap();
    assert_eq!(text.matches("name = ").count(), 22, "{text}");
}

#[test]
fn a_blocked_saved_rule_does_not_hold_up_the_others() {
    let _why = br_testwhy::why!("s21 D4: a rule saved while gate.protectSystem was off kept every later save refused once it was on, even switching that rule off; only new steps and switching a blocked rule on are refused");
    let bad = "[[rule]]\nname = \"bad\"\ntrigger = { manual = true }\nstep = [{ powershell = { command = \"reg add HKCU\\\\x\" } }]\n";
    let rig = Rig::new("");
    let protect = |on: bool| assert!(rig.core.settings().try_update(&json!({ "gate": { "protectSystem": on } })).is_none());
    let call = |c: GateCall| rig.rt.call(c, true).map_err(|e| e.to_string());
    let enable = |rule: &str, on: bool| call(GateCall::Enable { rule: rule.to_string(), on, presence_ok: true });
    let set = |toml: &str| call(GateCall::SetRule { toml: toml.to_string(), presence_ok: true, dry: false });
    protect(false);
    call(GateCall::Set { toml: format!("version = 1\n{TWO_RULES}{bad}"), base: None, presence_ok: true }).unwrap();
    protect(true);
    enable("a", false).unwrap();
    call(GateCall::DeleteRule { rule: "b".to_string(), presence_ok: true, dry: false }).unwrap();
    enable("bad", false).unwrap();
    for refused in [enable("bad", true), set(&bad.replace("add", "delete")), set(&bad.replace("\"bad\"", "\"bad2\""))] {
        assert!(refused.unwrap_err().contains("is blocked by Recall Gate protection"));
    }
    call(GateCall::DeleteRule { rule: "bad".to_string(), presence_ok: true, dry: false }).unwrap();
}

#[test]
fn only_reviewed_file_text_is_saved() {
    let _why = br_testwhy::why!("s21 D2: a direct edit and a rejected rules file were read again after Windows Hello, so a program that changed the file while the prompt was open got its own steps saved as trusted rules; the text must match the reviewed one, else its changes are shown first");
    let ps = |name: &str| format!("version = 1\n[[rule]]\nname = \"a\"\ntrigger = {{ manual = true }}\nstep = [{{ powershell = {{ command = \"Write-Output {name}\" }} }}]\n");
    let rig = Rig::new(TWO_RULES);
    let saved = || rig.rt.call(GateCall::Get, true).unwrap();
    let rejected = DataPaths::gate_rejected_dir(rig.dir.path()).join("rules-20261223-010203.toml");
    let begun: serde_json::Value = serde_json::from_str(&rig.rt.call(GateCall::EditBegin, true).unwrap()).unwrap();
    let nonce = begun["nonce"].as_str().unwrap().to_string();
    let edit = std::path::PathBuf::from(begun["path"].as_str().unwrap());
    fs::create_dir_all(rejected.parent().unwrap()).unwrap();
    for (file, tag) in [(&edit, "edit"), (&rejected, "rejected")] {
        let apply = |presence_ok: bool| {
            let call = match tag {
                "edit" => GateCall::EditApply { nonce: nonce.clone(), presence_ok },
                _ => GateCall::AcceptRejected { name: "rules-20261223-010203.toml".to_string(), presence_ok },
            };
            rig.rt.call(call, true).map_err(|e| e.to_string())
        };
        let shown = |r: Result<String, String>, what: &str| {
            let e = r.unwrap_err();
            assert!(e.starts_with("Confirm presence first.\n") && e.contains(what), "{tag}: {e}");
        };
        let (first, swapped) = (format!("{tag}-first"), format!("{tag}-swapped"));
        fs::write(file, ps(&first)).unwrap();
        shown(apply(tag == "edit"), &first);
        fs::write(file, ps(&swapped)).unwrap();
        shown(apply(true), &swapped);
        assert!(!saved().contains(&swapped), "{tag}: text nobody reviewed was saved");
        apply(true).unwrap();
        assert!(saved().contains(&swapped));
    }
}

#[test]
fn deleting_a_capture_leaves_runs_started_without_data_alone() {
    let _why = br_testwhy::why!("s21 review R1: deleting any capture stopped rules that a script or MCP had started without a payload, because every such run counted as data of unknown source; without a payload there is nothing to drop");
    let rig = Rig::new("[[rule]]\nname = \"a\"\noutside = true\nmax_running = 2\ntrigger = { manual = true }\nstep = [{ sleep = \"1s\" }, { notify = { text = \"ran {{ payload.payload }}\" } }]\n");
    let run = |payload: Option<serde_json::Value>| {
        let call = GateCall::Run { rule: "a".to_string(), dry: false, source: GateSource::Outside, payload, caller: None };
        rig.rt.call(call, true).unwrap();
    };
    run(None);
    run(Some(json!("SECRET")));
    rig.rt.on_purged(&PurgeNotice {
        reason: "purge".to_string(),
        ids: vec!["other".to_string()],
        from: None,
        to: None,
        newest: None,
        scope: None,
    });
    std::thread::sleep(Duration::from_millis(2_500));
    let notes = rig.notes.lock().unwrap().clone();
    assert!(notes.len() == 1 && !notes[0].contains("SECRET"), "{notes:?}");
}

#[test]
fn a_harmless_edit_after_a_declined_one_is_saved_without_a_prompt() {
    let _why = br_testwhy::why!("s21 review R5: after a powerful direct edit was declined and made harmless, applying it still asked for Windows Hello with nothing to review; only changes that need a review ask for one");
    let rig = Rig::new(TWO_RULES);
    let begun: serde_json::Value = serde_json::from_str(&rig.rt.call(GateCall::EditBegin, true).unwrap()).unwrap();
    let file = begun["path"].as_str().unwrap();
    let apply = || rig.rt.call(GateCall::EditApply { nonce: begun["nonce"].as_str().unwrap().to_string(), presence_ok: false }, true);
    let powerful = "version = 1\n[[rule]]\nname = \"a\"\ntrigger = { manual = true }\nstep = [{ powershell = { command = \"Write-Output x\" } }]\n";
    fs::write(file, powerful).unwrap();
    assert!(apply().unwrap_err().to_string().starts_with("Confirm presence first.\n"));
    fs::write(file, format!("version = 1\n{TWO_RULES}# harmless\n")).unwrap();
    apply().unwrap();
    assert!(rig.rt.call(GateCall::Get, true).unwrap().contains("# harmless"));
}

#[test]
fn a_review_does_not_outlive_a_rule_change_elsewhere() {
    let _why = br_testwhy::why!("s21 review R2: a direct edit was reviewed, then a powerful rule was switched off elsewhere; the second apply switched it on again without showing it, because the old review still counted; the review ends when the rules change");
    let ps = |name: &str| format!("[[rule]]\nname = \"{name}\"\ntrigger = {{ manual = true }}\nstep = [{{ powershell = {{ command = \"Write-Output {name}\" }} }}]\n");
    let rig = Rig::new(&ps("a"));
    let begun: serde_json::Value = serde_json::from_str(&rig.rt.call(GateCall::EditBegin, true).unwrap()).unwrap();
    fs::write(begun["path"].as_str().unwrap(), format!("version = 1\n{}{}", ps("a"), ps("b"))).unwrap();
    let apply = || {
        let call = GateCall::EditApply { nonce: begun["nonce"].as_str().unwrap().to_string(), presence_ok: true };
        rig.rt.call(call, true).map_err(|e| e.to_string())
    };
    let first = apply().unwrap_err();
    assert!(first.contains("Write-Output b") && !first.contains("Write-Output a"), "{first}");
    rig.rt.call(GateCall::Enable { rule: "a".to_string(), on: false, presence_ok: true }, true).unwrap();
    assert_eq!(apply().unwrap_err(), br_core::ERR_RULES_CHANGED);
    let again = apply().unwrap_err();
    assert!(again.contains("Write-Output a") && again.contains("Write-Output b"), "{again}");
    apply().unwrap();
}

const VAR_RULES: &str = r#"[vars]
last = "empty"

[[rule]]
name = "keep"
trigger = { capture = true }
step = [{ set = { last = "payload.text" } }]

[[rule]]
name = "say"
trigger = { active = true }
step = [{ notify = { text = "last {{ state.last }}" } }]
"#;

#[test]
fn a_delete_by_the_user_clears_rule_variables_d1() {
    let _why = br_testwhy::why!("D-1: a rule variable that holds captured text survived a panic delete and a normal delete, in memory and in the database; both put every variable back to its value in the rules file, retention leaves them");
    let notice = |reason: &str| PurgeNotice {
        reason: reason.to_string(),
        ids: Vec::new(),
        from: None,
        to: None,
        newest: None,
        scope: None,
    };
    let rig = Rig::new(VAR_RULES);
    let saved = || rig.core.store().unwrap().get_meta(br_core::GATE_VARS_META_KEY).unwrap().unwrap_or_default();
    rig.rt.event(seen("a", "SECRET"));
    assert!(until(|| saved().contains("SECRET"), Duration::from_secs(20)), "{}", saved());

    rig.rt.on_purged(&notice("retention"));
    rig.rt.event(GateEvent::Active);
    assert!(until(|| rig.saw("last SECRET"), Duration::from_secs(10)));

    rig.rt.on_purged(&notice("purge"));
    assert!(until(|| saved().contains("empty"), Duration::from_secs(5)), "{}", saved());
    assert!(!saved().contains("SECRET"));
    rig.rt.event(GateEvent::Active);
    assert!(until(|| rig.saw("last empty"), Duration::from_secs(10)));

    rig.rt.event(seen("b", "SECRET2"));
    std::thread::sleep(Duration::from_millis(300));
    rig.rt.on_purged(&notice("purge"));
    rig.rt.set_enabled(false);
    assert!(!saved().contains("SECRET"), "a value that was not saved yet: {}", saved());

    rig.core.store().unwrap().set_meta(br_core::GATE_VARS_META_KEY, Some("{\"last\":\"SECRET\"}")).unwrap();
    rig.rt.on_purged(&notice("purge"));
    assert_eq!("", saved(), "Recall Gate is off");
}

const CARRY_RULES: &str = r#"[vars]
last = "empty"
via = "empty"

[[rule]]
name = "keep"
trigger = { capture = { text_contains = "SECRET" } }
step = [{ set = { last = "payload.text" } }]

[[rule]]
name = "carries"
trigger = { capture = { text_contains = "OTHER" } }
step = [{ let = { x = "state.last" } }, { sleep = "1s" }, { set = { last = "x" } }, { notify = { text = "carried {{ x }}" } }]

[[rule]]
name = "unmarked"
trigger = { active = true }
step = [{ let = { x = "state.last" } }, { sleep = "1s" }, { set = { last = "x" } }, { emit = { message = "m", payload = { x = "{{ x }}" } } }, { notify = { text = "sent" } }]

[[rule]]
name = "hears"
trigger = { message = "m" }
step = [{ set = { via = "payload.x" } }, { notify = { text = "heard" } }]

[[rule]]
name = "new"
trigger = { idle = true }
step = [{ set = { via = "\"fresh\"" } }]
"#;

#[test]
fn a_waiting_run_never_writes_a_deleted_value_back_c1() {
    let _why = br_testwhy::why!("D-1 review C1: a run of another capture, or of a trigger without a capture, that had read a rule variable wrote the deleted text back after its sleep step, itself or by a message to another rule; marked runs stop and no run from before the delete changes a variable");
    let notice = PurgeNotice {
        reason: "purge".to_string(),
        ids: vec!["a".to_string()],
        from: None,
        to: None,
        newest: None,
        scope: None,
    };
    let rig = Rig::new(CARRY_RULES);
    let saved = || rig.core.store().unwrap().get_meta(br_core::GATE_VARS_META_KEY).unwrap().unwrap_or_default();
    rig.rt.event(seen("a", "SECRET"));
    assert!(until(|| saved().contains("SECRET"), Duration::from_secs(20)));
    rig.rt.event(seen("b", "OTHER"));
    std::thread::sleep(Duration::from_millis(400));
    rig.rt.on_purged(&notice);
    std::thread::sleep(Duration::from_millis(2_000));
    assert!(!rig.saw("carried SECRET"), "a marked run is stopped");
    rig.rt.set_enabled(false);
    assert!(!saved().contains("SECRET"), "marked: {}", saved());

    rig.core.store().unwrap().set_meta(br_core::GATE_VARS_META_KEY, Some("{\"last\":\"SECRET\"}")).unwrap();
    rig.rt.set_enabled(true);
    rig.rt.event(GateEvent::Active);
    std::thread::sleep(Duration::from_millis(400));
    rig.rt.on_purged(&notice);
    assert!(until(|| rig.saw("sent") && rig.saw("heard"), Duration::from_secs(10)));
    rig.rt.set_enabled(false);
    assert!(!saved().contains("SECRET"), "saved without a mark: {}", saved());

    rig.rt.set_enabled(true);
    rig.rt.event(GateEvent::Idle);
    std::thread::sleep(Duration::from_millis(400));
    rig.rt.set_enabled(false);
    assert!(saved().contains("fresh"), "a run after the delete still sets variables: {}", saved());
}
