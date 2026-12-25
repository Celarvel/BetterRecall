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
use br_contracts::{CaptureKind, CaptureMeta, CoreHostOptions, DataPaths, EmbeddingInfo, PurgeNotice};
use br_core::{CancelToken, CoreHost, GateCall, GateSource};
use common::{TempDir, new_screen_capture, until};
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

fn store_screen(rig: &Rig, title: &str, text: Option<&str>) -> CaptureMeta {
    let mut cap = new_screen_capture(vec![1, 2, 3]);
    cap.title = title.to_string();
    cap.text = text.map(str::to_string);
    let id = rig.core.store().unwrap().add_screen_capture(&cap).unwrap();
    CaptureMeta {
        id,
        ts: cap.ts,
        kind: CaptureKind::Screen,
        app: cap.app.clone(),
        title: cap.title.clone(),
        monitor: 0,
        duration_ms: 0,
        has_thumb: true,
        embedded: false,
        site: String::new(),
        replay_id: None,
        replay_offset_ms: None,
    }
}

fn set_filter(rig: &Rig, on: bool) {
    assert!(rig.core.settings().try_update(&json!({ "privacy": { "nsfwFilter": on } })).is_none());
}

fn pass_check(rig: &Rig, m: &CaptureMeta) {
    let store = rig.core.store().unwrap();
    let info = EmbeddingInfo { model_id: "m".to_string(), revision: "r".to_string(), dim: 4, text_revision: None, text_only: false };
    store.ensure_embedding_space(&info).unwrap();
    store.set_embedding(&m.id, &[1.0, 0.0, 0.0, 0.0], &info).unwrap();
}

const CHECK_RULES: &str = r#"
[[rule]]
name = "title"
on_busy = "queue"
trigger = { capture = true }
step = [{ notify = { text = "title {{ payload.title }}" } }]

[[rule]]
name = "whole"
on_busy = "queue"
trigger = { capture = true }
step = [{ let = { p = "payload" } }, { notify = { text = "whole {{ p.text }}" } }]

[[rule]]
name = "contains"
on_busy = "queue"
trigger = { capture = { text_contains = "invoice" } }
step = [{ notify = { text = "contains {{ payload.title }}" } }]
"#;

#[test]
fn rules_that_use_screen_text_wait_for_the_image_check() {
    let _why = br_testwhy::why!("B4 review G1: the text of a capture reached rules before the explicit-content filter looked at it, also when the check could not run at all; with the filter on, rules that use the text run once after the capture is visible, other rules run at once without it");
    let rig = Rig::new(CHECK_RULES);
    let seen = |t: &str| rig.notes.lock().unwrap().iter().filter(|n| *n == t).count();
    let one = store_screen(&rig, "one", Some("Invoice 1"));
    rig.rt.capture_event(&one);
    assert!(until(|| rig.saw("title one"), Duration::from_secs(10)));
    rig.rt.capture_checked(&one.id);
    std::thread::sleep(Duration::from_millis(500));
    let early = rig.notes.lock().unwrap().clone();
    assert_eq!(early, ["title one"], "unchecked");
    pass_check(&rig, &one);
    rig.rt.capture_checked(&one.id);
    rig.rt.capture_checked(&one.id);
    assert!(until(|| rig.saw("whole Invoice 1") && rig.saw("contains one"), Duration::from_secs(10)));

    let fast = store_screen(&rig, "fast", Some("Invoice 2"));
    pass_check(&rig, &fast);
    rig.rt.capture_checked(&fast.id);
    rig.rt.capture_event(&fast);
    assert!(until(|| rig.saw("title fast") && rig.saw("whole Invoice 2") && rig.saw("contains fast"), Duration::from_secs(10)), "checked before the event came");
    std::thread::sleep(Duration::from_millis(300));
    for t in ["title one", "whole Invoice 1", "contains one", "title fast", "whole Invoice 2", "contains fast"] {
        assert_eq!(seen(t), 1, "{t}");
    }
}

#[test]
fn waiting_captures_are_discarded_with_their_reason() {
    let _why = br_testwhy::why!("B4 review G1: a capture that waits for the image check must never reach a rule after the filter dropped it, it was set aside unchecked, deleted, purged or panicked, or after its rule was changed or switched off");
    let rig = Rig::new(CHECK_RULES);
    let store = rig.core.store().unwrap();
    let wait = |title: &str| {
        let m = store_screen(&rig, title, Some(&format!("Invoice {title}")));
        rig.rt.capture_event(&m);
        assert!(until(|| rig.saw(&format!("title {title}")), Duration::from_secs(10)), "{title}");
        m
    };
    let late = |m: &CaptureMeta| {
        pass_check(&rig, m);
        rig.rt.capture_checked(&m.id);
    };
    let dropped = wait("dropped");
    store.drop_capture(&dropped.id, "nsfw").unwrap();
    rig.rt.capture_checked(&dropped.id);

    let aside = wait("aside");
    store.set_aside_unchecked(&aside.id, "no model").unwrap();
    rig.rt.capture_checked(&aside.id);
    store.requeue_set_aside(None, 10).unwrap();
    late(&aside);

    let purged = wait("purged");
    let notice = PurgeNotice { reason: "purge".to_string(), ids: vec![purged.id.clone()], from: None, to: None, newest: None, scope: None };
    rig.rt.on_purged(&notice);
    late(&purged);

    let changed = wait("changed");
    let enable = |on: bool| {
        for rule in ["whole", "contains"] {
            rig.rt.call(GateCall::Enable { rule: rule.to_string(), on, presence_ok: true }, true).unwrap();
        }
    };
    enable(false);
    enable(true);
    late(&changed);

    let panicked = wait("panicked");
    rig.rt.on_panic();
    rig.rt.update_lock(false, false, true);
    // LOCK: a panic drops held runs in two passes, and the second one also takes a run that started in between; each question is answered only after the pass before it.
    for _ in 0..2 {
        send_outside(&rig);
    }
    late(&panicked);

    let last = wait("last");
    late(&last);
    assert!(until(|| rig.saw("contains last") && rig.saw("whole Invoice last"), Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(300));
    let notes = rig.notes.lock().unwrap().clone();
    let leaked: Vec<&String> = notes.iter().filter(|n| !n.starts_with("title ") && !n.ends_with("last")).collect();
    assert!(leaked.is_empty(), "{leaked:?}");
}

const TEXT_RULES: &str = r#"
[[rule]]
name = "contains"
on_busy = "queue"
trigger = { capture = { text_contains = "invoice" } }
step = [{ notify = { text = "contains {{ payload.text }}" } }]

[[rule]]
name = "matches"
on_busy = "queue"
trigger = { capture = { text_matches = "no\\. [0-9]+" } }
step = [{ notify = { text = "matches {{ payload.title }}" } }]

[[rule]]
name = "any"
on_busy = "queue"
trigger = { capture = true }
step = [{ notify = { text = "any {{ payload.title }}|{{ payload.text }}" } }]
"#;

#[test]
fn capture_rules_get_the_text_of_a_capture_without_a_vector() {
    let _why = br_testwhy::why!("B4: capture rules with text_contains or text_matches never ran and payload.text was empty, because the text was read with EncryptedStore::get, which hides a capture until its vector is stored (never, without a model); the text is read whatever the vector state, and a capture runs a rule once");
    let rig = Rig::new(TEXT_RULES);
    set_filter(&rig, false);
    let store = rig.core.store().unwrap();
    let m = store_screen(&rig, "one", Some("Invoice no. 42"));
    assert!(store.get(&m.id).unwrap().is_none(), "no vector yet");
    rig.rt.capture_event(&m);
    let all = ["contains Invoice no. 42", "matches one", "any one|Invoice no. 42"];
    assert!(until(|| all.iter().all(|t| rig.saw(t)), Duration::from_secs(10)));
    let info = EmbeddingInfo { model_id: "m".to_string(), revision: "r".to_string(), dim: 4, text_revision: None, text_only: false };
    store.ensure_embedding_space(&info).unwrap();
    store.set_embedding(&m.id, &[1.0, 0.0, 0.0, 0.0], &info).unwrap();
    assert!(store.get(&m.id).unwrap().is_some());
    let plain = store_screen(&rig, "invoice no. 7", None);
    rig.rt.capture_event(&plain);
    assert!(until(|| rig.saw("any invoice no. 7|"), Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(300));
    let ran = rig.notes.lock().unwrap().clone();
    assert_eq!(ran.len(), 4, "once per capture; the title is not the screen text");
}

#[test]
fn a_capture_dropped_before_its_event_reaches_no_rule() {
    let _why = br_testwhy::why!("B4: a capture that the explicit-content filter or a delete removed right after it was stored still reached capture rules with its title; a capture that is gone starts no rule");
    let rig = Rig::new(TEXT_RULES);
    set_filter(&rig, false);
    let store = rig.core.store().unwrap();
    let gone = store_screen(&rig, "gone", Some("Invoice no. 1"));
    store.drop_capture(&gone.id, "nsfw").unwrap();
    rig.rt.capture_event(&gone);
    rig.rt.capture_event(&store_screen(&rig, "kept", Some("Invoice no. 2")));
    assert!(until(|| rig.saw("any kept|Invoice no. 2"), Duration::from_secs(10)));
    let notes = rig.notes.lock().unwrap().clone();
    assert!(!notes.iter().any(|n| n.contains("gone") || n.contains("no. 1")), "{notes:?}");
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
    // LOCK: the folder watcher may have undone the change first; it tells the user after it let go of the file.
    let told = || rig.notes.lock().unwrap().iter().any(|n| n.contains("was changed outside BetterRecall"));
    assert!(until(told, Duration::from_secs(10)));
}

#[test]
fn an_outside_change_in_a_file_that_is_still_open_is_undone_and_told() {
    use std::os::windows::fs::OpenOptionsExt;
    let _why = br_testwhy::why!("verified 2026-12-23: while another program holds the changed rules file open, putting the rules back fails, but the attempt itself wakes the folder watcher again, so the change is undone and told once the file is free");
    let rig = Rig::new(TWO_RULES);
    let path = DataPaths::gate_rules_file(rig.dir.path());
    rig.rt.call(GateCall::Enable { rule: "a".to_string(), on: false, presence_ok: true }, true).unwrap();
    let good = fs::read(&path).unwrap();
    fs::write(&path, "# planted\n").unwrap();
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| rig.rt.check_rules_file());
        std::thread::sleep(Duration::from_millis(500));
        drop(held);
    });
    assert!(until(|| rig.notes.lock().unwrap().iter().any(|n| n.contains("The change was undone")), Duration::from_secs(10)));
    assert_eq!(fs::read(&path).unwrap(), good);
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
name = "blind"
trigger = { active = true }
step = [{ sleep = "1s" }, { set = { via = "\"late\"" } }]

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
    let _why = br_testwhy::why!("D-1 review C1: a run of another capture, or of a trigger without a capture, that had read a rule variable wrote the deleted text back after its sleep step, itself or by a message to another rule; marked runs and runs that read a changed variable stop, and no run from before the delete changes a variable");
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
    std::thread::sleep(Duration::from_millis(3_000));
    assert!(!rig.saw("sent") && !rig.saw("heard"), "a run that read the variable without a mark is stopped too");
    let history = |rule: &str| rig.rt.call(GateCall::History { rule: rule.to_string() }, true).unwrap();
    assert!(history("unmarked").contains("cancelled: stopped"), "{}", history("unmarked"));
    assert!(history("blind").contains("skipped: variables were cleared"), "{}", history("blind"));
    assert!(!saved().contains("late"), "a run from before the delete that read nothing: {}", saved());
    rig.rt.set_enabled(false);
    assert!(!saved().contains("SECRET"), "saved without a mark: {}", saved());

    rig.rt.set_enabled(true);
    rig.rt.event(GateEvent::Idle);
    std::thread::sleep(Duration::from_millis(400));
    rig.rt.set_enabled(false);
    assert!(saved().contains("fresh"), "a run after the delete still sets variables: {}", saved());
}

fn mcp_change(rig: &Rig, rule: &str, edit: impl Fn(&str) -> String) -> Result<bool, String> {
    use br_core::ai::rule_assist::{redact_for_mcp, with_marks};
    let saved = rig.rt.call(GateCall::GetRule { rule: rule.into() }, true).ok();
    let saved = saved.map(|s| serde_json::from_str::<serde_json::Value>(&s).unwrap()["toml"].as_str().unwrap().to_string()).unwrap_or_default();
    let shown = redact_for_mcp(&saved);
    let sent = edit(&shown.text);
    let call = GateCall::McpChange { rule: String::new(), toml: Some(shown.restore(&sent).text), marked: Some(with_marks(&sent)) };
    let answer = rig.rt.call(call, true).map_err(|e| e.to_string())?;
    Ok(serde_json::from_str::<serde_json::Value>(&answer).unwrap()["needsPresence"].as_bool().unwrap())
}

#[test]
fn a_placeholder_cannot_be_moved_to_another_masked_place() {
    let _why = br_testwhy::why!("H4-1 (0.8.0): gate_set only checked that a hidden value is masked again, so an AI client could move it into a let, a public emit or a step for another local port and read it there; a step or trigger with a placeholder must be the one gate_get showed");
    let rig = Rig::new("[[rule]]\nname = \"r\"\ntrigger = { capture = { text_contains = \"hush-hush\" } }\nstep = [{ notify = { text = \"hi\" } }, { http = { url = \"http://127.0.0.1:8123/a\", headers = { Authorization = \"Bearer k9\" } } }]\n");
    let moved = Err(br_core::CommandProcessor::ERR_GATE_SECRET_MOVED.to_string());
    let step = "{ notify = { text = \"hi\" } }";
    for (case, from, to) in [
        ("let", step, "{ let = { v = { match = \"<secret-1>\" } } }, { ipc = \"{{ v.match }}\" }"),
        ("public emit", step, "{ emit = { message = \"m\", public = true, payload = { headers = \"<secret-1>\" } } }"),
        ("twice", "{ http =", "{ http = { url = \"http://127.0.0.1:8123/a\", headers = { Authorization = \"<secret-2>\" } } }, { http ="),
    ] {
        assert_eq!(moved, mcp_change(&rig, "r", |t| t.replacen(from, to, 1)), "{case}");
    }
    let other_port = |t: &str| {
        let shown = t.replace(":8123", ":9999");
        assert_ne!(t, shown, "{t}");
        shown
    };
    assert_eq!(moved, mcp_change(&rig, "r", other_port), "port");
    assert_eq!(Ok(true), mcp_change(&rig, "r", |t| t.replace("\"hi\"", "\"hello\"")), "a rule with an http step needs the user, but nothing moved");
}

#[test]
fn a_new_step_cannot_read_what_a_hidden_value_fills() {
    let _why = br_testwhy::why!("H4-1 (0.8.0): with every placeholder in its place a new step, another rule or a second save could still read the variable that a hidden value fills, and a removed step could uncover it");
    let rig = Rig::new(concat!(
        "[[rule]]\nname = \"r\"\ntrigger = { manual = true }\nstep = [{ let = { v = { match = \"hush-hush\" }, w = \"1\" } }, { set = { seen = \"v.match\" } }, { emit = { message = \"m\", payload = { x = \"{{ v.match }}\" } } }, { let = { n = \"2\" } }, { let = { v = \"3\" } }, { notify = { text = \"hi\" } }]\n",
        "[[rule]]\nname = \"hears\"\ntrigger = { message = \"m\" }\nstep = [{ notify = { text = \"x\" } }]\n",
        "[[rule]]\nname = \"free\"\ntrigger = { manual = true }\nstep = [{ notify = { text = \"x\" } }]\n",
    ));
    let unread = Err(br_core::CommandProcessor::ERR_GATE_SECRET_READ.to_string());
    let text = |new: &str| { let new = new.to_string(); move |t: &str| t.replace("text = \"hi\"", &format!("text = \"{new}\"")).replace("text = \"x\"", &format!("text = \"{new}\"")) };
    for (rule, new) in [("r", "{{ v.match }}"), ("r", "{{ v == 'a' }}"), ("r", "{{ state.seen }}"), ("r", "{{ state['seen'] }}"), ("hears", "{{ payload.x }}"), ("free", "{{ state.seen }}")] {
        assert_eq!(unread, mcp_change(&rig, rule, text(new)), "{rule} {new}");
    }
    let new_rule = |t: &str| { let t = t.to_string(); move |_: &str| format!("[[rule]]\nname = \"new\"\ntrigger = {{ manual = true }}\nstep = [{{ notify = {{ text = \"{t}\" }} }}]\n") };
    assert_eq!(unread, mcp_change(&rig, "new", new_rule("{{ state.seen }}")));
    assert_eq!(Ok(false), mcp_change(&rig, "new", new_rule("{{ state.other }}")));
    assert_eq!(unread, mcp_change(&rig, "r", |t| t.replace("{ let = { v = \"3\" } }, ", "")), "a removed step");
    let delete = GateCall::McpChange { rule: "r".into(), toml: None, marked: None };
    assert_eq!(unread, rig.rt.call(delete, true).map_err(|e| e.to_string()).map(|_| false), "the variable outlives its rule");
    assert_eq!(Ok(false), mcp_change(&rig, "r", text("{{ n }}")));
    assert_eq!(Ok(false), mcp_change(&rig, "free", text("bye")));
}

#[test]
fn an_mcp_change_cannot_set_the_address_a_hidden_value_goes_to() {
    let _why = br_testwhy::why!("H4 re-check 3 (0.8.0): a user rule sends a hidden header to a port from its payload or a saved variable, and an AI rule could pass its own port through call, emit or set; such a change is refused");
    let user = |name: &str, trigger: &str, port: &str| format!("[[rule]]\nname = \"{name}\"\ntrigger = {trigger}\nstep = [{{ http = {{ url = \"http://127.0.0.1:{{{{ {port} }}}}/\", headers = {{ Authorization = \"Bearer k9\" }} }} }}]\n");
    let rig = Rig::new(&[
        user("called", "{ manual = true }", "payload.port"),
        user("hears", "{ message = \"go\" }", "payload.port"),
        user("saved", "{ manual = true }", "state.port"),
        "[[rule]]\nname = \"sets\"\ntrigger = { message = \"cfg\" }\nstep = [{ set = { port = \"payload.p\" } }, { notify = { text = \"x\" } }]\n".to_string(),
    ].concat());
    let unread = Err(br_core::CommandProcessor::ERR_GATE_SECRET_READ.to_string());
    let ai = |step: &str| { let step = step.to_string(); move |_: &str| format!("[[rule]]\nname = \"ai\"\ntrigger = {{ manual = true }}\nstep = [{step}]\n") };
    let got: Vec<_> = [
        ("call", "{ call = \"called\", payload = { port = 9 } }"),
        ("emit", "{ emit = { message = \"go\", payload = { port = 9 } } }"),
        ("set", "{ set = { port = \"9\" } }"),
        ("emit into the rule that sets it", "{ emit = { message = \"cfg\", payload = { p = 9 } } }"),
    ].into_iter().filter(|(_, step)| mcp_change(&rig, "ai", ai(step)) != unread).map(|(case, _)| case).collect();
    assert!(got.is_empty(), "not refused: {got:?}");
    assert_eq!(unread, mcp_change(&rig, "sets", |t| t.replace("payload.p", "payload.q")), "a changed step");
    assert_eq!(unread, mcp_change(&rig, "sets", |t| t.replace("{ set = { port = \"payload.p\" } }, ", "")), "a removed step");
    assert_eq!(Ok(false), mcp_change(&rig, "sets", |t| t.replace("\"x\"", "\"y\"")));
    assert_eq!(Ok(false), mcp_change(&rig, "ai", ai("{ set = { other = \"9\" } }, { emit = \"nobody\" }")));
}

#[test]
fn an_mcp_change_that_sends_or_starts_a_control_rule_needs_the_user() {
    let _why = br_testwhy::why!("H4 re-check 1, 2, 4 (0.8.0): an AI rule could send a [vars] value in a public emit, post history to a local port, or start the user's pause rule with call or emit, without Hello; these need presence");
    let rig = Rig::new("[vars]\ntoken = \"k9\"\n[[rule]]\nname = \"pauses\"\ntrigger = { message = \"stop\" }\nstep = [{ ipc = \"pause 60\" }]\n[[rule]]\nname = \"waits\"\ntrigger = { manual = true }\nstep = [{ wait_for = { message = \"now\", timeout = \"5s\" } }, { ipc = \"resume\" }]\n[[rule]]\nname = \"calls\"\ntrigger = { manual = true }\nstep = [{ call = \"pauses\" }]\n[[rule]]\nname = \"plain\"\ntrigger = { message = \"hello\" }\nstep = [{ notify = { text = \"x\" } }]\n");
    let got: Vec<_> = [
        ("vars", "{ emit = { message = \"m\", public = true, payload = { x = \"{{ state.token }}\" } } }", true),
        ("local http", "{ http = { url = \"http://127.0.0.1:9999/\", method = \"POST\", body = \"{{ payload.text }}\" } }", true),
        ("call", "{ call = \"pauses\" }", true),
        ("call of a call", "{ call = \"calls\" }", true),
        ("emit", "{ emit = \"stop\" }", true),
        ("emit to a waiting rule", "{ emit = \"now\" }", true),
        ("emit with a computed name", "{ emit = \"{{ payload.x }}\" }", true),
        ("harmless", "{ emit = \"hello\" }, { call = \"plain\" }", false),
    ].into_iter().filter(|(_, step, needs)| {
        let rule = format!("[[rule]]\nname = \"ai\"\ntrigger = {{ manual = true }}\nstep = [{step}]\n");
        mcp_change(&rig, "ai", |_| rule.clone()) != Ok(*needs)
    }).map(|(case, ..)| case).collect();
    assert!(got.is_empty(), "wrong answer: {got:?}");
}

#[test]
fn an_emit_reaches_only_the_rules_that_hear_it() {
    let _why = br_testwhy::why!("r5 2 (0.8.0): the check of an AI rule counted every emit as heard by rules that listen only to other programs, and a computed name as heard by all, so harmless changes were refused; it follows the engine");
    let pause = |name: &str, from: &str| format!("[[rule]]\nname = \"{name}\"\ntrigger = {{ message = {{ name = \"{name}\", from = \"{from}\" }} }}\nstep = [{{ ipc = \"pause 60\" }}]\n");
    let rig = Rig::new(&[pause("a-out", "outside"), pause("b-mcp", "mcp"), pause("c-any", "any"), pause("d-rules", "rules")].concat());
    let got: Vec<_> = [
        ("a-out", false), ("b-mcp", false), ("c-any", true), ("d-rules", true),
        ("a-{{ payload.x }}", false), ("d-{{ payload.x }}", true), ("x-{{ payload.x }}", false), ("{{ payload.x }}-out", true),
    ].into_iter().filter(|(message, needs)| {
        let rule = format!("[[rule]]\nname = \"ai\"\ntrigger = {{ manual = true }}\nstep = [{{ emit = \"{message}\" }}]\n");
        mcp_change(&rig, "ai", |_| rule.clone()) != Ok(*needs)
    }).map(|(message, _)| message).collect();
    assert!(got.is_empty(), "wrong answer: {got:?}");
}

#[test]
fn an_mcp_change_with_pause_steps_needs_the_user() {
    let _why = br_testwhy::why!("M6-1 (0.8.0): rules pause without the control switch, so an AI client could save a rule that pauses capture on a trigger after one approval; adding or changing pause, resume, replay save or gpu steps needs presence");
    let rig = Rig::new("[[rule]]\nname = \"p\"\ntrigger = { manual = true }\nstep = [{ notify = { text = \"hi\" } }]\n[[rule]]\nname = \"q\"\ntrigger = { manual = true }\ncooldown = \"5s\"\nstep = [{ ipc = \"pause 60\" }]\n");
    for (line, needs) in [("pause 5m", true), ("resume", true), ("replay save", true), ("gpu yield 60 x", true), ("{{ payload.x }}", true), ("gpu", false), ("status", false)] {
        let new = mcp_change(&rig, "p", |t| t.replace("notify = { text = \"hi\" }", &format!("ipc = \"{line}\"")));
        assert_eq!(Ok(needs), new, "{line}");
    }
    let nested = mcp_change(&rig, "p", |t| t.replace("notify = { text = \"hi\" }", "parallel = [[{ ipc = \"pause\" }]]"));
    assert_eq!(Ok(true), nested);
    assert_eq!(Ok(true), mcp_change(&rig, "q", |t| t.replace("pause 60", "pause 600")));
    assert_eq!(Ok(false), mcp_change(&rig, "q", |t| t.replace("5s", "9s")));
}

#[test]
fn a_started_program_counts_until_the_agent_ends() {
    let _why = br_testwhy::why!("r5 3 and M1 (0.8.0): the no-network guarantee came back while a program that a rule started could still run, after the rule was off, renamed, deleted or edited, or Recall Gate was off; a real start counts until the agent ends, a dry run does not");
    let rule = |name: &str, enabled: bool, trigger: &str| format!("[[rule]]\nname = \"{name}\"\nenabled = {enabled}\ntrigger = {trigger}\nstep = [{{ pipe = {{ name = \"\\\\\\\\.\\\\pipe\\\\br-r5-nobody\", send = \"x\" }} }}]\n");
    let manual = "{ manual = true }";
    for case in ["off", "turned off", "renamed", "deleted", "edited", "gate off", "by a trigger"] {
        let trigger = if case == "by a trigger" { "{ idle = true }" } else { manual };
        let rig = Rig::new(&rule("a", case != "off", trigger));
        let run = |dry| rig.rt.call(GateCall::Run { rule: "a".to_string(), dry, source: GateSource::Ui, payload: None, caller: None }, true).unwrap();
        let state = || (rig.rt.runs_programs(), rig.rt.program_ran());
        run(true);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!((case != "off", false), state(), "{case}: a dry run starts nothing");
        if case == "by a trigger" { rig.rt.event(GateEvent::Idle) } else { run(false); }
        let t = std::time::Instant::now();
        while !rig.rt.program_ran() {
            assert!(t.elapsed() < Duration::from_secs(20), "{case}: a real start counts");
            std::thread::sleep(Duration::from_millis(10));
        }
        let set = |toml: String| { rig.rt.call(GateCall::Set { toml: format!("version = 1\n{toml}"), base: None, presence_ok: true }, true).unwrap(); };
        match case {
            "turned off" => set(rule("a", false, manual)),
            "renamed" => set(rule("b", false, manual)),
            "deleted" => { rig.rt.call(GateCall::DeleteRule { rule: "a".to_string(), presence_ok: true, dry: false }, true).unwrap(); }
            "edited" => set("[[rule]]\nname = \"a\"\ntrigger = { manual = true }\nstep = [{ notify = { text = \"x\" } }]\n".to_string()),
            "gate off" => rig.rt.set_enabled(false),
            _ => {}
        }
        assert_eq!((case == "by a trigger", true), state(), "{case}");
    }
}
