// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.7.0 fallback alerts: one registry of the fallbacks running right now (agent sources plus the
//! worker's list from its replies), sent to the UI in `AgentStatus.fallbacks`; a tray balloon once
//! when one starts; log lines at start and end.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use br_contracts::{ActiveFallback, WorkerFallbacks};

use crate::util::AgentLog;

pub const RENOTIFY_AFTER: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
struct State {
    agent: BTreeMap<String, ActiveFallback>,
    worker: Vec<ActiveFallback>,
    worker_conn: u64,
    worker_gen: Option<u64>,
    notified: HashMap<String, Option<Instant>>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static NEXT_WORKER_CONN: AtomicU64 = AtomicU64::new(0);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

fn bump() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

pub fn set(id: &str, fallback: &str, device: Option<String>, failures: u32) {
    with(|s| {
        if let Some(f) = s.agent.get_mut(id) {
            if f.fallback != fallback || f.device != device {
                f.fallback = fallback.to_string();
                f.device = device;
                f.failures = failures;
                bump();
            }
            return;
        }
        AgentLog::warn(&format!(
            "fallback start: {id} | {fallback} | device {} | {failures} failures",
            device.as_deref().unwrap_or("-")
        ));
        s.agent.insert(
            id.to_string(),
            ActiveFallback {
                id: id.to_string(),
                component: id.to_string(),
                fallback: fallback.to_string(),
                device,
                failures,
                since_unix_ms: chrono::Utc::now().timestamp_millis(),
            },
        );
        bump();
    });
}

pub fn set_once(id: &str, fallback: &str, told: bool) {
    let known = with(|s| {
        let known = s.agent.contains_key(id);
        if !told {
            s.notified.remove(id);
        } else if !known {
            s.notified.insert(id.to_string(), None);
        }
        known
    });
    if known && !told {
        clear(id);
    }
    set(id, fallback, None, 1);
}

pub fn clear(id: &str) {
    with(|s| {
        if let Some(f) = s.agent.remove(id) {
            let secs = (chrono::Utc::now().timestamp_millis() - f.since_unix_ms).max(0) / 1000;
            AgentLog::info(&format!("fallback end: {id} after {secs} s"));
            bump();
        }
    });
}

pub const SHELL_SURFACE_ID: &str = "shell-surface-stuck";

pub const AMD_OFF_ID: &str = "amd-off";
pub const AMD_MODEL_ID: &str = "amd-model";

pub const SHORTAGE_ID: &str = "shortage";
pub const HARDWARE_MOVED_ID: &str = "hardware-moved";

pub const LOCAL_AI_ID: &str = "local-ai";
static LOCAL_AI_FAILURES: AtomicU32 = AtomicU32::new(0);

pub fn note_local_ai(failed: bool) {
    if failed {
        let n = LOCAL_AI_FAILURES.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        if n >= br_core::ai::local_ai::FAILURES_BEFORE_ALERT {
            set(LOCAL_AI_ID, "local AI requests fail", None, n);
        }
    } else {
        LOCAL_AI_FAILURES.store(0, Ordering::Release);
        clear(LOCAL_AI_ID);
    }
}

pub fn local_ai_settings(ai: &br_contracts::AiSettings) {
    if !(ai.enabled && br_contracts::AiDefaults::is_local(ai)) {
        LOCAL_AI_FAILURES.store(0, Ordering::Release);
        clear(LOCAL_AI_ID);
    }
}

pub fn begin_worker() -> u64 {
    NEXT_WORKER_CONN.fetch_add(1, Ordering::AcqRel).saturating_add(1)
}

pub fn note_worker_from(conn: u64, f: Option<&WorkerFallbacks>) {
    let Some(f) = f else { return };
    with(|s| apply_worker(s, conn, f));
}

fn apply_worker(s: &mut State, conn: u64, f: &WorkerFallbacks) {
    if conn < s.worker_conn {
        return;
    }
    if conn > s.worker_conn {
        s.worker_conn = conn;
        s.worker_gen = None;
    } else if s.worker_gen.is_some_and(|prev| f.generation <= prev) {
        return;
    }
    for old in &s.worker {
        if !f.active.iter().any(|n| n.id == old.id) {
            AgentLog::info(&format!("fallback end: worker {}", old.id));
        }
    }
    for new in &f.active {
        if !s.worker.iter().any(|o| o.id == new.id) {
            AgentLog::warn(&format!(
                "fallback start: worker {} | {} | device {} | {} failures",
                new.id,
                new.fallback,
                new.device.as_deref().unwrap_or("-"),
                new.failures
            ));
        }
    }
    s.worker_gen = Some(f.generation);
    s.worker = f.active.clone();
    bump();
}

pub fn snapshot() -> Vec<ActiveFallback> {
    with(|s| all_of(s))
}

fn all_of(s: &State) -> Vec<ActiveFallback> {
    let twice = |w: &ActiveFallback| w.component.starts_with("isolation-") && s.agent.contains_key(&w.component);
    let mut all: Vec<ActiveFallback> = s.agent.values().cloned().collect();
    all.extend(s.worker.iter().filter(|w| !twice(w)).cloned());
    all.sort_by(|a, b| a.since_unix_ms.cmp(&b.since_unix_ms).then_with(|| a.id.cmp(&b.id)));
    all
}

pub fn due_notifications(now: Instant) -> Vec<ActiveFallback> {
    let active = snapshot();
    with(|s| {
        s.notified.retain(|id, cleared_at| {
            if active.iter().any(|f| &f.id == id) {
                *cleared_at = None;
                true
            } else {
                let at = *cleared_at.get_or_insert(now);
                now.saturating_duration_since(at) < RENOTIFY_AFTER
            }
        });
        let mut due = Vec::new();
        for f in active {
            if !s.notified.contains_key(&f.id) {
                s.notified.insert(f.id.clone(), None);
                due.push(f);
            }
        }
        due
    })
}

fn model_name(model: &str) -> &'static str {
    match model {
        "embedder" => "Search",
        "ocr" => "Text recognition",
        "nsfw" => "The NSFW filter",
        "ner" => "Name and address detection",
        "whisper" => "Speech to text",
        _ => "An AI model",
    }
}

fn shortage_text(what: &str) -> &'static str {
    match what {
        "speech" => "Speech to text has been slower than the recording for a day of use. A smaller speech model needs less. BetterRecall does not change it by itself.",
        "memory" => "The AI models do not fit into the memory limit. Raise the limit, choose a higher preset, or use Lite text recognition. BetterRecall does not change this by itself.",
        _ => "Text recognition and search have been too slow for a day of use. Lite text recognition needs less. BetterRecall does not change it by itself.",
    }
}

pub fn balloon_text(f: &ActiveFallback) -> (&'static str, String) {
    let body = match f.component.as_str() {
        "ocr-windows" => "BetterRecall OCR keeps failing on the NPU, so Windows OCR reads the screen instead.".to_string(),
        "whisper-off" => "The speech model keeps failing to load, so audio is not turned into text.".to_string(),
        "explicit-text-off" => "The check for explicit text does not work, so windows with explicit text are saved.".to_string(),
        "integration-webhook" => "A Recall Gate webhook keeps failing, so its events are not delivered.".to_string(),
        "integration-home-assistant" => "Calls to Home Assistant keep failing, so Recall Gate rules cannot control it.".to_string(),
        "backup-failed" => return ("The automatic backup was not made", "Settings > Backup shows why. BetterRecall tries again in an hour.".to_string()),
        "no-unlock-password" => return ("This PC has no unlock password", "The one from the backup was not taken over. Set one in Settings > Security.".to_string()),
        "recovery-code" => return ("Recovery code changed", "The recovery code from before the restore no longer works. Create a new one in Settings > Security.".to_string()),
        "restore-unread" => return ("Check your history", br_core::backup::restore::UNREADABLE.to_string()),
        "restored-rules" => return ("A backup was restored", "Restored rules are off until you review them in Recall Gate.".to_string()),
        SHELL_SURFACE_ID => "Alt+Tab, Task View or a taskbar preview stays open, so the replay is black and no screens are saved.".to_string(),
        "local-ai" => "Your local AI server keeps failing, so AI Ask and AI Rule Assist cannot get answers.".to_string(),
        "integration-home-assistant-link" => "BetterRecall cannot connect to Home Assistant, so Home Assistant triggers do not fire.".to_string(),
        "isolation-process-dacl" => "BetterRecall could not lock down its process memory, so other programs running as you on this PC may be able to read captured screens from memory.".to_string(),
        "isolation-wer" => "BetterRecall could not opt out of Windows crash reporting, so a crash report could include captured screen data.".to_string(),
        "isolation-replay-lock" => "BetterRecall could not keep recent replay video in RAM only, so recent replay video could be written to disk (the page file).".to_string(),
        AMD_OFF_ID => {
            let body = match f.fallback.as_str() {
                "wrong" => "A model gave wrong results on the AMD graphics, so BetterRecall uses the processor. It tries again after a driver update.",
                "crash" => "A model crashed on the AMD graphics, so BetterRecall uses the processor. It tries again after a driver update.",
                "reset" => "The AMD graphics stopped responding while a model ran, so BetterRecall uses the processor. It tries again after a driver update.",
                _ => "Several models do not work on the AMD graphics, so BetterRecall uses the processor. It tries again after a driver update.",
            };
            return ("AMD graphics turned off", body.to_string());
        }
        AMD_MODEL_ID => {
            let names: Vec<&str> = f.fallback.split(',').map(model_name).collect();
            let body = format!("Not working on the AMD graphics: {}. The processor is used instead. BetterRecall tries again after a driver update.", names.join(", "));
            return ("Fault on the AMD graphics", body);
        }
        SHORTAGE_ID => return ("The AI models need more than this PC may give them", shortage_text(&f.fallback).to_string()),
        HARDWARE_MOVED_ID => {
            return (
                "Device choices are automatic now",
                "BetterRecall now chooses where each AI model runs. Your earlier device choices were set to Automatic. You can choose devices again in Settings > Performance and hardware.".to_string(),
            );
        }
        c if c.starts_with("device-") => {
            let what = model_name(&c["device-".len()..]);
            format!("{what} kept failing on a graphics device and now runs on another device.")
        }
        _ => "Part of BetterRecall keeps failing and runs on a fallback.".to_string(),
    };
    // PRIVACY: a memory-isolation step did not engage; it is not a fallback, so the title does not say so.
    let title = if f.component.starts_with("isolation-") {
        "BetterRecall could not turn on a protection"
    } else {
        "BetterRecall is running on a fallback"
    };
    (title, format!("{body} Open BetterRecall for details."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use br_contracts::ActiveFallback;

    fn fb(component: &str) -> ActiveFallback {
        ActiveFallback {
            id: component.to_string(),
            component: component.to_string(),
            fallback: String::new(),
            device: None,
            failures: 1,
            since_unix_ms: 0,
        }
    }

    #[test]
    fn a_protection_that_fails_in_the_worker_is_listed_once() {
        let _why = br_testwhy::why!("0.8.0 round 5: a protection step that failed in the worker was only in its log; it is an alert like the same step of the agent, and one line when both fail");
        let mut s = State::default();
        let mut w = fb("isolation-process-dacl");
        w.id = "worker-isolation-process-dacl".to_string();
        apply_worker(&mut s, 1, &WorkerFallbacks { generation: 0, active: vec![w, fb("device-ocr")] });
        let ids = |s: &State| all_of(s).into_iter().map(|f| f.id).collect::<Vec<_>>();
        assert_eq!(vec!["device-ocr", "worker-isolation-process-dacl"], ids(&s));
        s.agent.insert("isolation-process-dacl".to_string(), fb("isolation-process-dacl"));
        assert_eq!(vec!["device-ocr", "isolation-process-dacl"], ids(&s));
    }

    #[test]
    fn isolation_failures_have_their_own_balloon_text() {
        let _why = br_testwhy::why!(
            "F1: a failed memory-isolation step (process-dacl, wer-exclusion, replay-lock) must warn the user with its own message, not fall through to the generic fallback balloon"
        );
        let (_, generic) = balloon_text(&fb("something-unmatched"));
        for c in ["isolation-process-dacl", "isolation-wer", "isolation-replay-lock"] {
            let (title, body) = balloon_text(&fb(c));
            assert_eq!(title, "BetterRecall could not turn on a protection");
            assert_ne!(body, generic, "{c} must have its own balloon message");
        }
    }
}
