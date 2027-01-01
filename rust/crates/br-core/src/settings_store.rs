// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use br_contracts::{
    DataPaths, HotkeySettings, PerfContext, Settings, hotkey_ok, parse_jsonc_object,
    valid_ai_endpoint, valid_hotkey, valid_ocr_languages, validate_settings,
};
use serde_json::{Map, Value};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

use br_contracts::bypass::{BypassFeature, BypassTerms};

use crate::bypass::{Bypass, BypassToken};
use crate::bypass_ends::Saved;
use crate::cancel::ListenerGuard;
use crate::core_json::CoreJson;
use crate::log::Log;
use crate::store::EncryptedStore;
use crate::win32;

type ChangedHandler = Arc<dyn Fn(&Settings) + Send + Sync>;
static NEXT_LISTENER_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) const LIMIT_KEYS: [&str; 6] = [
    "retention.days",
    "retention.progressiveAfterDays",
    "retention.progressiveOverDays",
    "storage.minFreeGb",
    "storage.maxGb",
    "storage.overwrite",
];

static GATE_AUTO_ENABLED: AtomicBool = AtomicBool::new(false);

pub struct SettingsStore {
    path: PathBuf,
    is_new: bool,
    gate: Mutex<State>,
    write_gate: Mutex<()>,
    changed: Arc<Mutex<Vec<(u64, ChangedHandler)>>>,
    commit_seq: AtomicU64,
    notify_gate: Mutex<NotifyState>,
    notify_cv: Condvar,
    perf_ctx: Mutex<PerfContext>,
    approved: Mutex<BTreeSet<&'static str>>,
    bypass: Arc<Bypass>,
    bypass_saving: Mutex<()>,
}

struct NotifyState {
    owner: Option<thread::ThreadId>,
    started_seq: u64,
    delivered_seq: u64,
    pending: Option<(u64, Settings)>,
}

struct State {
    current: Settings,
    load_error: Option<String>,
    load_retry: bool,
    lost: Vec<&'static str>,
}

impl SettingsStore {
    pub const ERR_UNREADABLE: &'static str =
        "settings.json could not be read. Reset the settings or fix the file first.";

    pub const ERR_WRITE: &'static str = "settings.json could not be written.";
    pub const ERR_WRITE_FULL: &'static str = "settings.json could not be written: the drive is full.";

    pub const ERR_BYPASS_KEY: &'static str =
        "Bypass permissions can only be turned on in the BetterRecall window.";

    pub const READ_RETRIES: usize = 3;
    pub const READ_RETRIES_IN_SAVE: usize = 40;
    pub const READ_RETRY_DELAY_MS: u64 = 25;

    pub fn load(home: &Path) -> Self {
        let path = DataPaths::settings_file(home);
        let mut settings = Settings::default();
        let mut write = false;
        let mut load_error: Option<String> = None;
        let mut load_retry = false;
        let mut lost = LIMIT_KEYS.to_vec();
        let is_new = !path.exists() && !restore_unfinished_save(&path);

        if !is_new {
            match read_shared_retry(&path) {
                Ok(json) => match Self::parse_file(home, &json) {
                    Ok((loaded, changed, missing)) => {
                        lost = missing;
                        settings = loaded;
                        write = changed;
                    }
                    Err(why) => {
                        Log::warn_err(
                            "settings.json unreadable, defaults used until the next save; file left as it is, copy kept as settings.json.bad",
                            &why,
                        );
                        let _ = fs::copy(&path, bad_path(&path));
                        settings = Self::defaults_for_unreadable();
                        load_error = Some("settings.json is not valid JSON.".to_string());
                    }
                },
                Err(e) => {
                    Log::warn_err(
                        "settings.json unreadable, defaults used until the next save; file left as it is, copy kept as settings.json.bad",
                        &format!("{:?}", e.kind()),
                    );
                    let _ = fs::copy(&path, bad_path(&path));
                    settings = Self::defaults_for_unreadable();
                    load_error = Some("settings.json could not be read.".to_string());
                    load_retry = e.kind() != io::ErrorKind::InvalidData;
                }
            }
        } else {
            write = true;
            // PRIVACY: With a signed baseline this is no new install, its settings.json is gone. The filter starts at the level from before 0.8.0, never below what was signed.
            if DataPaths::settings_guard_file(home).exists() {
                settings = Self::defaults_for_unreadable();
            }
        }

        let bypass = Bypass::at(path.parent().unwrap_or(Path::new("")));
        let store = Self {
            path,
            is_new,
            gate: Mutex::new(State {
                current: settings,
                load_error,
                load_retry,
                lost,
            }),
            write_gate: Mutex::new(()),
            changed: Arc::new(Mutex::new(Vec::new())),
            commit_seq: AtomicU64::new(1),
            notify_gate: Mutex::new(NotifyState {
                owner: None,
                started_seq: 0,
                delivered_seq: 0,
                pending: None,
            }),
            notify_cv: Condvar::new(),
            perf_ctx: Mutex::new(PerfContext::default()),
            approved: Mutex::new(BTreeSet::new()),
            bypass: Arc::new(bypass),
            bypass_saving: Mutex::new(()),
        };
        if write
            && let Err(e) = store.save()
        {
            Log::warn_err("settings.json could not be written", &format!("{:?}", e.kind()));
        }
        store
    }

    fn parse_file(home: &Path, json: &str) -> Result<(Settings, bool, Vec<&'static str>), String> {
        let mut obj = parse_jsonc_object(json)?;
        let gate_changed =
            Self::migrate_gate_enabled_070(&mut obj, DataPaths::gate_rules_file(home).exists());
        let http_changed = Self::migrate_integrations_http_070(&mut obj);
        let (loaded, changed) = load_lenient(&mut obj);
        let lost = lost_limits_in(obj, &loaded);
        Ok((loaded, changed || gate_changed || http_changed, lost))
    }

    // PRIVACY: Listeners are not told here. The caller checks the loaded values against the signed baseline first and then calls renotify().
    pub fn retry_failed_read(&self) -> bool {
        let _write_guard = self.write_gate.lock().expect("settings write gate");
        if !self.gate.lock().expect("settings gate").load_retry {
            return false;
        }
        let json = match read_shared(&self.path) {
            Ok(j) => j,
            Err(e) => {
                if e.kind() == io::ErrorKind::InvalidData {
                    self.gate.lock().expect("settings gate").load_retry = false;
                }
                return false;
            }
        };
        let home = self.home();
        match Self::parse_file(home, &json) {
            Ok((loaded, changed, lost)) => {
                if changed && let Err(e) = self.write_file(&loaded, &lost) {
                    Log::warn_err("settings.json could not be written", &format!("{:?}", e.kind()));
                }
                let mut st = self.gate.lock().expect("settings gate");
                st.current = loaded;
                st.lost = lost;
                st.load_error = None;
                st.load_retry = false;
                Log::info("settings.json readable again, settings loaded");
                true
            }
            Err(why) => {
                Log::warn_err("settings.json unreadable, defaults stay until the next save", &why);
                let mut st = self.gate.lock().expect("settings gate");
                st.load_error = Some("settings.json is not valid JSON.".to_string());
                st.load_retry = false;
                false
            }
        }
    }

    pub fn read_only(home: &Path) -> Settings {
        read_shared_retry(&DataPaths::settings_file(home))
            .ok()
            .and_then(|json| parse_jsonc_object(&json).ok())
            .map(|mut obj| load_lenient(&mut obj).0)
            .unwrap_or_default()
    }

    pub fn current(&self) -> Settings {
        self.gate.lock().expect("settings gate").current.clone()
    }

    pub fn set_perf_context(&self, ctx: PerfContext) -> bool {
        let mut g = self.perf_ctx.lock().expect("perf_ctx lock");
        if *g == ctx {
            return false;
        }
        *g = ctx;
        true
    }

    pub fn perf_context(&self) -> PerfContext {
        self.perf_ctx.lock().expect("perf_ctx lock").clone()
    }

    pub fn effective_of(&self, stored: &Settings) -> Settings {
        let mut eff = br_contracts::edition::effective_settings(stored, win32::windows_build());
        let ctx = self.perf_context();
        br_contracts::performance::apply(&mut eff, &ctx);
        eff
    }

    pub fn effective(&self) -> Settings {
        self.effective_of(&self.current())
    }

    pub fn file_path(&self) -> &Path {
        &self.path
    }

    pub fn is_new(&self) -> bool {
        self.is_new
    }

    pub fn load_error(&self) -> Option<String> {
        self.gate.lock().expect("settings gate").load_error.clone()
    }

    pub fn on_changed(&self, handler: impl Fn(&Settings) + Send + Sync + 'static) {
        let id = NEXT_LISTENER_ID.fetch_add(1, Ordering::Relaxed);
        self.changed
            .lock()
            .expect("changed lock")
            .push((id, Arc::new(handler)));
    }

    pub fn on_changed_guarded(
        &self,
        handler: impl Fn(&Settings) + Send + Sync + 'static,
    ) -> ListenerGuard {
        let id = NEXT_LISTENER_ID.fetch_add(1, Ordering::Relaxed);
        self.changed
            .lock()
            .expect("changed lock")
            .push((id, Arc::new(handler)));
        let list = self.changed.clone();
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(lid, _)| *lid != id);
        })
    }

    pub fn bypass(&self) -> &Arc<Bypass> {
        &self.bypass
    }

    fn sets_bypass(partial: &Value) -> bool {
        partial.get("security").is_some_and(|s| s.get("bypass").is_some())
    }

    // PRIVACY: the only way a bypass starts. The caller proves the identity check, and a panic in the meantime wins.
    pub fn turn_bypass_on(
        &self,
        features: &[BypassFeature],
        minutes: i64,
        epoch: u64,
        checked: BypassToken,
    ) -> Result<(), String> {
        // LOCK: a tick between the save and the start would take the new entry for an ended one.
        let _saving = self.bypass_saving.lock().unwrap_or_else(|e| e.into_inner());
        let term = self.bypass.starting(minutes).ok_or("Invalid minutes.")?;
        self.change_bypass(|t| features.iter().for_each(|f| t.set(*f, term)))?;
        if self.bypass.activate(features, term, epoch, &checked) {
            self.bypass.forget_seen_time();
            return Ok(());
        }
        self.drop_ended_bypass();
        Err("Bypass permissions stayed off.".to_string())
    }

    // PRIVACY: the end is recorded beside settings.json first, so it also counts after a restart when another program holds that file.
    pub fn end_bypass(&self, features: &[BypassFeature], db: Option<&EncryptedStore>) -> Result<(), String> {
        self.bypass.end_stored(features, &self.current().security.bypass);
        let kept = self.bypass.save_ends(self.home(), db) != Saved::No;
        self.change_bypass(|t| {
            features.iter().for_each(|f| {
                t.remove(*f);
            });
        })?;
        if kept { Ok(()) } else { Err(Self::ERR_WRITE.to_string()) }
    }

    // PRIVACY: true while an end is known only to this run; after a restart the stored bypass could be on again.
    pub fn bypass_end_unsaved(&self) -> bool {
        self.bypass.ends_only_in_memory()
    }

    fn home(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new(""))
    }

    pub(crate) fn forget_bypass_ends(&self, features: &[BypassFeature], db: &EncryptedStore, epoch: u64) -> bool {
        // LOCK: a tick that has read the old ends must not write them back after this.
        let _saving = self.bypass_saving.lock().unwrap_or_else(|e| e.into_inner());
        self.bypass.forget_ends(self.home(), db, features, epoch)
    }

    // PRIVACY: what is over goes out of the file and its signed copy too; a save that failed is tried again on the next tick.
    pub(crate) fn save_ended_bypass(&self, db: Option<&EncryptedStore>) {
        let _saving = self.bypass_saving.lock().unwrap_or_else(|e| e.into_inner());
        self.bypass.save_ends(self.home(), db);
        self.drop_ended_bypass();
    }

    fn drop_ended_bypass(&self) {
        if !self.bypass.loaded() || self.current().security.bypass.is_empty() {
            return;
        }
        let live: Vec<String> = self.bypass.active().into_iter().map(|a| a.feature).collect();
        let over: Vec<BypassFeature> =
            BypassFeature::ALL.into_iter().filter(|f| !live.iter().any(|l| l == f.id())).collect();
        if let Err(e) = self.change_bypass(|t| {
            over.iter().for_each(|f| {
                t.remove(*f);
            });
        }) {
            Log::warn_err("bypass: end not saved, tried again", &e);
        }
    }

    fn change_bypass(&self, change: impl FnOnce(&mut BypassTerms)) -> Result<(), String> {
        let (next, seq) = {
            let _write_guard = self.write_gate.lock().expect("settings write gate");
            let mut next = {
                let st = self.gate.lock().expect("settings gate");
                if st.load_error.is_some() {
                    return Err(Self::ERR_UNREADABLE.to_string());
                }
                st.current.clone()
            };
            let before = next.security.bypass.clone();
            change(&mut next.security.bypass);
            if next.security.bypass == before {
                return Ok(());
            }
            if let Err(e) = self.write_file(&next, &self.lost_limits()) {
                Log::warn_err("settings.json could not be written", &format!("{:?}", e.kind()));
                return Err(Self::write_error(&e).to_string());
            }
            self.gate.lock().expect("settings gate").current = next.clone();
            (next, self.commit_seq.fetch_add(1, Ordering::SeqCst))
        };
        self.raise_changed(seq, &next);
        Ok(())
    }

    pub fn preview_update(&self, partial: &Value) -> Result<(Settings, Settings), String> {
        if Self::sets_bypass(partial) {
            return Err(Self::ERR_BYPASS_KEY.to_string());
        }
        let current = {
            let st = self.gate.lock().expect("settings gate");
            if st.load_error.is_some() {
                return Err(Self::ERR_UNREADABLE.to_string());
            }
            st.current.clone()
        };
        let eff = self.effective_of(&current);
        let merged = merge_and_validate(&current, Some(&eff), partial)?;
        Ok((current, merged))
    }

    pub fn try_update(&self, partial: &Value) -> Option<String> {
        if !partial.is_object() {
            return Some("Invalid JSON.".to_string());
        }
        if Self::sets_bypass(partial) {
            return Some(Self::ERR_BYPASS_KEY.to_string());
        }
        let (next, seq) = {
            let _write_guard = self.write_gate.lock().expect("settings write gate");
            let current = {
                let st = self.gate.lock().expect("settings gate");
                if st.load_error.is_some() {
                    return Some(Self::ERR_UNREADABLE.to_string());
                }
                st.current.clone()
            };
            let eff = self.effective_of(&current);
            let parsed = match merge_and_validate(&current, Some(&eff), partial) {
                Ok(p) => p,
                Err(e) => return Some(e),
            };

            let lost = self.lost_limits().into_iter().filter(|k| limit_in(partial, k).is_none()).collect();
            if let Err(e) = self.write_file(&parsed, &lost) {
                Log::warn_err("settings.json could not be written", &format!("{:?}", e.kind()));
                return Some(Self::write_error(&e).to_string());
            }
            {
                let mut st = self.gate.lock().expect("settings gate");
                st.current = parsed.clone();
                st.load_error = None;
                st.load_retry = false;
                st.lost = lost;
            }
            let seq = self.commit_seq.fetch_add(1, Ordering::SeqCst);
            (parsed, seq)
        };
        self.raise_changed(seq, &next);
        None
    }

    pub fn reset_unreadable(&self) -> io::Result<bool> {
        let (snapshot, seq) = {
            let _write_guard = self.write_gate.lock().expect("settings write gate");
            let snapshot = {
                let st = self.gate.lock().expect("settings gate");
                if st.load_error.is_none() {
                    return Ok(false);
                }
                st.current.clone()
            };
            if self.path.exists()
                && let Err(e) = fs::copy(&self.path, bad_path(&self.path))
            {
                Log::warn_err(
                    "settings reset: copy to settings.json.bad failed, nothing reset",
                    &format!("{:?}", e.kind()),
                );
                return Err(io::Error::new(
                    e.kind(),
                    "settings.json could not be kept as settings.json.bad, so nothing was reset.",
                ));
            }
            self.write_file(&snapshot, &self.lost_limits())
                .map_err(|e| io::Error::new(e.kind(), Self::write_error(&e)))?;
            {
                let mut st = self.gate.lock().expect("settings gate");
                st.load_error = None;
                st.load_retry = false;
            }
            let seq = self.commit_seq.fetch_add(1, Ordering::SeqCst);
            (snapshot, seq)
        };
        Log::info("settings.json reset to defaults (the unreadable file is kept as settings.json.bad)");
        self.raise_changed(seq, &snapshot);
        Ok(true)
    }

    pub fn save(&self) -> io::Result<()> {
        let _write_guard = self.write_gate.lock().expect("settings write gate");
        let snapshot = self.current();
        self.write_file(&snapshot, &self.lost_limits())?;
        let mut st = self.gate.lock().expect("settings gate");
        st.load_error = None;
        st.load_retry = false;
        Ok(())
    }

    pub fn replace(&self, mut next: Settings) -> Result<Option<String>, io::Error> {
        if let Some(bad) = Self::validate(&next) {
            return Ok(Some(format!("Invalid {bad}.")));
        }
        let seq = {
            let _write_guard = self.write_gate.lock().expect("settings write gate");
            next.security.bypass = next.security.bypass.capped_by(&self.current().security.bypass);
            let (was, new) = (self.limits(), limits_of(&next));
            let lost = self.lost_limits().into_iter().filter(|k| was.get(*k) == new.get(*k)).collect();
            self.write_file(&next, &lost)?;
            let mut st = self.gate.lock().expect("settings gate");
            st.current = next.clone();
            st.load_error = None;
            st.load_retry = false;
            st.lost = lost;
            self.commit_seq.fetch_add(1, Ordering::SeqCst)
        };
        self.raise_changed(seq, &next);
        Ok(None)
    }

    // PRIVACY: limits that were missing or invalid in settings.json; the file keeps them missing until they are settled, so a restart in between does not take the defaults for the user's choice.
    pub fn lost_limits(&self) -> Vec<&'static str> {
        self.gate.lock().expect("settings gate").lost.clone()
    }

    pub(crate) fn limits(&self) -> Map<String, Value> {
        limits_of(&self.current())
    }

    // PRIVACY: a limit of `asked` that the user set since then is no longer lost and wins.
    pub(crate) fn restore_limits(
        &self,
        values: &Map<String, Value>,
        asked: &[&'static str],
    ) -> Option<bool> {
        let _write_guard = self.write_gate.lock().expect("settings write gate");
        let current = self.current();
        let mut json = serde_json::to_value(&current).ok()?;
        let lost = self.lost_limits();
        if lost.is_empty() {
            return Some(false);
        }
        let set = |k: &str| asked.contains(&k) && !lost.contains(&k);
        for (k, v) in values.iter().filter(|(k, _)| !set(k)) {
            let (sec, key) = k.split_once('.')?;
            json.get_mut(sec)?.as_object_mut()?.insert(key.to_string(), v.clone());
        }
        let next: Settings = serde_json::from_value(json).ok()?;
        if Self::validate(&next).is_some() {
            return None;
        }
        let written = self.write_file(&next, &Vec::new());
        let mut st = self.gate.lock().expect("settings gate");
        st.current = next.clone();
        match written {
            Ok(()) => st.lost.clear(),
            Err(e) => Log::warn_err("settings.json could not be written", &format!("{:?}", e.kind())),
        }
        Some(next != current)
    }

    pub fn renotify(&self) {
        let (snapshot, seq) = {
            let _write_guard = self.write_gate.lock().expect("settings write gate");
            (self.current(), self.commit_seq.fetch_add(1, Ordering::SeqCst))
        };
        self.raise_changed(seq, &snapshot);
    }

    // PRIVACY: Keys the user lowered with approval while the signed baseline could not be written; the next baseline write takes them over instead of restoring them.
    pub fn approve_weaker(&self, keys: &[&'static str]) {
        self.approved.lock().unwrap_or_else(|e| e.into_inner()).extend(keys);
    }

    pub(crate) fn approved(&self, key: &str) -> bool {
        self.approved.lock().unwrap_or_else(|e| e.into_inner()).contains(key)
    }

    pub(crate) fn take_approved(&self) -> BTreeSet<&'static str> {
        std::mem::take(&mut *self.approved.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn validate(s: &Settings) -> Option<&'static str> {
        validate_settings(s)
    }

    pub fn valid_hotkey(s: &str) -> bool {
        valid_hotkey(s)
    }

    pub fn hotkey_ok(h: &HotkeySettings, s: &str) -> bool {
        hotkey_ok(h, s)
    }

    pub fn valid_ocr_languages(v: &str) -> bool {
        valid_ocr_languages(v)
    }

    pub fn valid_ai_endpoint(url: &str) -> bool {
        valid_ai_endpoint(url)
    }

    pub fn migrate_legacy(obj: &mut Map<String, Value>) -> bool {
        let mut migrated = false;
        if let Some(old) = obj
            .get_mut("keyframes")
            .and_then(Value::as_object_mut)
            .and_then(|kf| kf.remove("maxGb"))
        {
            if !matches!(obj.get("storage"), Some(Value::Object(_))) {
                obj.insert("storage".to_string(), Value::Object(Map::new()));
            }
            if let Some(Value::Object(st)) = obj.get_mut("storage")
                && !st.contains_key("maxGb")
                && !old.is_null()
            {
                st.insert("maxGb".to_string(), old);
            }
            if let Some(Value::Object(kf)) = obj.get_mut("keyframes")
                && kf.get("format").and_then(Value::as_str) == Some("webp")
            {
                kf.insert("format".to_string(), Value::String("avif".to_string()));
            }
            if let Some(Value::Object(cap)) = obj.get_mut("capture")
                && cap.get("dirtyMinPercent").and_then(Value::as_f64) == Some(0.5)
            {
                cap.insert("dirtyMinPercent".to_string(), serde_json::json!(15.0));
            }
            Log::info("settings: keyframes.maxGb moved to storage.maxGb");
            migrated = true;
        }
        if !matches!(obj.get("performance"), Some(Value::Object(_))) {
            let custom = br_contracts::performance::differing_mode_keys(obj);
            obj.insert(
                "performance".to_string(),
                serde_json::json!({
                    "mode": "normal",
                    "batteryMode": "low",
                    "custom": custom,
                }),
            );
            migrated = true;
        }
        migrated
    }

    pub fn migrate_nsfw_046(obj: &mut Map<String, Value>) -> bool {
        let Some(Value::Object(p)) = obj.get_mut("privacy") else {
            return false;
        };
        let had = p.remove("nsfwGrid").is_some()
            | p.remove("nsfwDetector").is_some()
            | p.remove("nsfwDetectorThreshold").is_some();
        if had {
            Log::info("settings: NSFW grid and detector keys removed (0.4.6 filter)");
        }
        had
    }

    pub fn migrate_ocr_original_050(obj: &mut Map<String, Value>) -> bool {
        let Some(Value::Object(ocr)) = obj.get_mut("ocr") else {
            return false;
        };
        if ocr.get("model").and_then(Value::as_str).map(str::trim) != Some("original") {
            return false;
        }
        ocr.insert("model".to_string(), Value::String("auto".to_string()));
        if let Some(Value::Object(perf)) = obj.get_mut("performance")
            && let Some(Value::Array(custom)) = perf.get_mut("custom")
        {
            custom.retain(|k| k.as_str() != Some("ocr.model"));
        }
        Log::info("settings: ocr.model original (PaddleOCR) removed, auto used");
        true
    }

    pub fn migrate_ipc_work_while_locked_060(obj: &mut Map<String, Value>) -> bool {
        let Some(Value::Object(ipc)) = obj.get_mut("ipc") else {
            return false;
        };
        let Some(old) = ipc.remove("requireUnlocked") else {
            return false;
        };
        if !ipc.contains_key("workWhileLocked")
            && let Some(req) = old.as_bool()
        {
            ipc.insert("workWhileLocked".to_string(), Value::Bool(!req));
        }
        Log::info("settings: ipc.requireUnlocked migrated to ipc.workWhileLocked");
        true
    }

    // PRIVACY: the new switches cover more than the old ones, so an old one that was on is off now and only leaves a notice.
    pub fn migrate_bypass_080(obj: &mut Map<String, Value>) -> bool {
        let (mut had, mut was_on) = (false, false);
        for sec in ["ai", "mcp"] {
            if let Some(Value::Object(s)) = obj.get_mut(sec)
                && let Some(old) = s.remove("bypassPermissions")
            {
                had = true;
                was_on |= old.as_bool().unwrap_or(false);
            }
        }
        if was_on {
            if !matches!(obj.get("ui"), Some(Value::Object(_))) {
                obj.insert("ui".to_string(), Value::Object(Map::new()));
            }
            if let Some(Value::Object(ui)) = obj.get_mut("ui") {
                ui.insert("bypassNotice".to_string(), Value::Bool(true));
            }
            Log::info("settings: the old Bypass Permissions switches were on and are off now (0.8.0)");
        }
        had
    }

    // PRIVACY: moves only the device a model runs on. The precision of the image filter and every switch for what is hidden stay as they were.
    pub fn migrate_hardware_080(obj: &mut Map<String, Value>) -> bool {
        let had_performance = matches!(obj.get("performance"), Some(Value::Object(_)));
        if had_performance && obj["performance"].get("hardwareMoved").is_some() {
            return false;
        }
        for (sec, key) in REMOVED_ROWS {
            if let Some(Value::Object(section)) = obj.get_mut(sec) {
                section.remove(key);
            }
        }
        if had_performance {
            if let Some(Value::Array(custom)) = obj["performance"].get_mut("custom") {
                custom.retain(|k| !REMOVED_ROWS.iter().any(|(sec, key)| k.as_str() == Some(&format!("{sec}.{key}"))));
            }
            keep_only_own_model_choices(obj);
        } else {
            let mut perf = Map::new();
            for (k, v) in [("mode", "normal"), ("batteryMode", "low")] {
                perf.insert(k.to_string(), Value::from(v));
            }
            perf.insert("custom".to_string(), Value::from(br_contracts::performance::differing_mode_keys(obj)));
            obj.insert("performance".to_string(), Value::Object(perf));
        }
        let mut moved = Vec::new();
        for (sec, key) in OLD_DEVICE_CHOICES {
            let Some(value) = obj.get_mut(sec).and_then(Value::as_object_mut).and_then(|s| s.get_mut(key)) else {
                continue;
            };
            if value.as_str().is_some_and(|v| !matches!(v.trim(), "" | "auto")) {
                *value = Value::from("auto");
                moved.push(format!("{sec}.{key}"));
            }
        }
        if let Some(Value::Object(inf)) = obj.get_mut("inference")
            && !inf.contains_key("amdMode")
            && inf.get("amdExperimental").and_then(Value::as_bool) == Some(true)
        {
            inf.insert("amdMode".to_string(), Value::from("on"));
            inf.insert("amdPackages".to_string(), Value::Bool(true));
            inf.insert("amdExperimental".to_string(), Value::Bool(false));
        }
        if !moved.is_empty() {
            section_of(obj, "ui").insert("hardwareNotice".to_string(), Value::from("new"));
            Log::info(&format!("settings: old device choices are automatic now ({}, 0.8.0)", moved.join(", ")));
        }
        section_of(obj, "performance").insert("hardwareMoved".to_string(), Value::Bool(true));
        true
    }

    pub fn migrate_gate_enabled_070(obj: &mut Map<String, Value>, rules_exist: bool) -> bool {
        if !matches!(obj.get("gate"), Some(Value::Object(_))) {
            obj.insert("gate".to_string(), Value::Object(Map::new()));
        }
        let Some(Value::Object(gate)) = obj.get_mut("gate") else {
            return false;
        };
        if gate.contains_key("enabled") {
            return false;
        }
        gate.insert("enabled".to_string(), Value::Bool(rules_exist));
        Log::info(if rules_exist {
            "settings: gate.enabled added, on because saved rules exist (0.7.0)"
        } else {
            "settings: gate.enabled added, off (0.7.0)"
        });
        GATE_AUTO_ENABLED.store(rules_exist, Ordering::SeqCst);
        true
    }

    pub fn migrate_integrations_http_070(obj: &mut Map<String, Value>) -> bool {
        let had_hosts = obj
            .get("gate")
            .and_then(|g| g.get("allowHosts"))
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|h| h.as_str().is_some_and(|s| !s.trim().is_empty())));
        if !matches!(obj.get("integrations"), Some(Value::Object(_))) {
            obj.insert("integrations".to_string(), Value::Object(Map::new()));
        }
        let Some(Value::Object(integ)) = obj.get_mut("integrations") else {
            return false;
        };
        if integ.contains_key("http") {
            return false;
        }
        integ.insert("http".to_string(), Value::Bool(had_hosts));
        Log::info(if had_hosts {
            "settings: integrations.http added, on because gate.allowHosts has hosts (0.7.0)"
        } else {
            "settings: integrations.http added, off (0.7.0)"
        });
        true
    }

    // PRIVACY: Before 0.8.0 the filter level was strongest by default. A file without a readable level comes from such an install, so it keeps that level.
    pub fn keep_nsfw_level_080(obj: &mut Map<String, Value>) -> bool {
        if !matches!(obj.get("privacy"), Some(Value::Object(_))) {
            obj.insert("privacy".to_string(), Value::Object(Map::new()));
        }
        let Some(Value::Object(privacy)) = obj.get_mut("privacy") else {
            return false;
        };
        let level = privacy.get("nsfwLevel").and_then(Value::as_str);
        if level.is_some_and(|l| br_contracts::nsfw::NSFW_LEVELS.contains(&l)) {
            return false;
        }
        privacy.insert("nsfwLevel".to_string(), Value::from(br_contracts::nsfw::LEVEL_BEFORE_080));
        true
    }

    fn defaults_for_unreadable() -> Settings {
        let mut s = Settings::default();
        s.privacy.nsfw_level = br_contracts::nsfw::LEVEL_BEFORE_080.to_string();
        s
    }

    pub fn gate_auto_enabled() -> bool {
        GATE_AUTO_ENABLED.swap(false, Ordering::SeqCst)
    }

    fn raise_changed(&self, seq: u64, s: &Settings) {
        let me = thread::current().id();
        let mut to_deliver = {
            let mut st = self.notify_gate.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(owner) = st.owner {
                let latest = st.pending.as_ref().map_or(st.started_seq, |(p, _)| *p);
                if seq > latest {
                    st.pending = Some((seq, s.clone()));
                }
                if owner == me {
                    return;
                }
                while st.delivered_seq < seq && st.owner.is_some() {
                    st = self.notify_cv.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                return;
            }
            if seq <= st.started_seq {
                return;
            }
            st.owner = Some(me);
            st.started_seq = seq;
            (seq, s.clone())
        };

        loop {
            let (cur_seq, cur_settings) = to_deliver;
            let handlers: Vec<ChangedHandler> = self
                .changed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(_, h)| h.clone())
                .collect();
            for h in handlers {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(&cur_settings)))
                    .is_err()
                {
                    Log::error("settings Changed handler failed");
                }
            }
            let mut st = self.notify_gate.lock().unwrap_or_else(|e| e.into_inner());
            if cur_seq > st.delivered_seq {
                st.delivered_seq = cur_seq;
            }
            if let Some((next_seq, next_settings)) = st.pending.take() {
                st.started_seq = next_seq;
                to_deliver = (next_seq, next_settings);
                self.notify_cv.notify_all();
                continue;
            }
            st.owner = None;
            self.notify_cv.notify_all();
            return;
        }
    }

    pub fn write_error(e: &io::Error) -> &'static str {
        if e.kind() == io::ErrorKind::StorageFull { Self::ERR_WRITE_FULL } else { Self::ERR_WRITE }
    }

    fn write_file(&self, s: &Settings, lost: &Vec<&'static str>) -> io::Result<()> {
        let json = if lost.is_empty() {
            CoreJson::to_pretty_string(s)
        } else {
            serde_json::to_value(s).and_then(|mut v| {
                for (sec, key) in lost.iter().filter_map(|k| k.split_once('.')) {
                    if let Some(Value::Object(section)) = v.get_mut(sec) {
                        section.remove(key);
                    }
                }
                CoreJson::to_pretty_string(&v)
            })
        }
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        crate::atomic_file::write(&self.path, json.as_bytes())
    }
}

const REMOVED_ROWS: [(&str, &str); 2] = [("keyframes", "thumbCacheMb"), ("audio", "maxSegmentS")];

const OLD_DEVICE_CHOICES: [(&str, &str); 6] = [
    ("ocr", "device"),
    ("inference", "device"),
    ("inference", "runtime"),
    ("inference", "gpuAdapter"),
    ("privacy", "nsfwDevice"),
    ("privacy", "nsfwGpuAdapter"),
];

fn section_of<'a>(obj: &'a mut Map<String, Value>, name: &str) -> &'a mut Map<String, Value> {
    let section = obj.entry(name.to_string()).or_insert_with(|| Value::Object(Map::new()));
    if !section.is_object() {
        *section = Value::Object(Map::new());
    }
    section.as_object_mut().expect("section is an object")
}

fn keep_only_own_model_choices(obj: &mut Map<String, Value>) {
    for (sec, key, auto) in [("ocr", "model", Value::from("auto")), ("inference", "imageTokens", Value::from(0))] {
        let full = format!("{sec}.{key}");
        let custom = obj.get_mut("performance").and_then(|p| p.get_mut("custom")).and_then(Value::as_array_mut);
        let own = custom.is_some_and(|c| {
            let before = c.len();
            c.retain(|k| k.as_str() != Some(full.as_str()));
            c.len() < before
        });
        if !own
            && let Some(Value::Object(s)) = obj.get_mut(sec)
            && s.contains_key(key)
        {
            s.insert(key.to_string(), auto);
        }
    }
}

fn limit_in<'a>(json: &'a Value, key: &str) -> Option<&'a Value> {
    let (sec, key) = key.split_once('.')?;
    json.get(sec)?.get(key)
}

fn limits_of(s: &Settings) -> Map<String, Value> {
    let json = serde_json::to_value(s).unwrap_or_default();
    LIMIT_KEYS
        .iter()
        .filter_map(|k| Some(((*k).to_string(), limit_in(&json, k)?.clone())))
        .collect()
}

fn lost_limits_in(file: Map<String, Value>, used: &Settings) -> Vec<&'static str> {
    let (file, used) = (Value::Object(file), limits_of(used));
    LIMIT_KEYS.into_iter().filter(|k| limit_in(&file, k) != used.get(*k)).collect()
}

fn bad_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".bad");
    PathBuf::from(os)
}

// PRIVACY: a crash in the middle of a save leaves only the temp file; without it the excluded apps and the retention would fall back to the defaults.
fn restore_unfinished_save(path: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return false;
    };
    let temps = || -> Vec<PathBuf> {
        let mut found: Vec<_> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                let file = e.file_name();
                let file = file.to_string_lossy();
                file.starts_with(&format!("{name}.")) && file.ends_with(".tmp")
            })
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        found.sort();
        found.into_iter().rev().map(|(_, p)| p).collect()
    };
    for _ in 0..40 {
        if temps().is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
        if path.exists() {
            return true;
        }
    }
    let whole = |p: &PathBuf| {
        read_shared_retry(p).is_ok_and(|json| parse_jsonc_object(&json).is_ok_and(|o| !o.is_empty()))
    };
    let Some(temp) = temps().into_iter().find(whole) else {
        return path.exists();
    };
    match fs::rename(&temp, path) {
        Ok(()) => Log::warn("settings.json was missing after an unfinished save; the saved copy is used"),
        Err(e) => Log::warn_err("settings.json is missing and its saved copy could not be used", &format!("{:?}", e.kind())),
    }
    true
}

fn read_shared_retry(path: &Path) -> io::Result<String> {
    let mut attempt = 0;
    loop {
        match read_shared(path) {
            Err(e)
                if e.kind() != io::ErrorKind::InvalidData
                    && (attempt < SettingsStore::READ_RETRIES
                        || (attempt < SettingsStore::READ_RETRIES_IN_SAVE
                            && !br_contracts::atomic_file::temps_of(path).is_empty())) =>
            {
                attempt += 1;
                thread::sleep(Duration::from_millis(SettingsStore::READ_RETRY_DELAY_MS));
            }
            r => return r,
        }
    }
}

fn read_shared(path: &Path) -> io::Result<String> {
    let share = (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0;
    let mut f = OpenOptions::new().read(true).share_mode(share).open(path)?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let s = String::from_utf8(bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(s.strip_prefix('\u{FEFF}').unwrap_or(&s).to_string())
}

fn same_kind(schema_val: &Value, incoming: &Value) -> bool {
    matches!(
        (schema_val, incoming),
        (Value::Null, _)
            | (Value::Bool(_), Value::Bool(_))
            | (Value::Number(_), Value::Number(_))
            | (Value::String(_), Value::String(_))
            | (Value::Array(_), Value::Array(_))
            | (Value::Object(_), Value::Object(_))
    )
}

fn try_deserialize_obj(map: &Map<String, Value>) -> Option<Settings> {
    serde_json::from_value::<Settings>(Value::Object(map.clone())).ok()
}

fn merge_and_validate(
    current: &Settings,
    effective: Option<&Settings>,
    partial: &Value,
) -> Result<Settings, String> {
    let Value::Object(partial_obj) = partial else {
        return Err("Invalid JSON.".to_string());
    };
    let Value::Object(schema) = serde_json::to_value(Settings::default())
        .map_err(|_| "Invalid JSON.".to_string())?
    else {
        return Err("Invalid JSON.".to_string());
    };
    let Value::Object(mut merged) = serde_json::to_value(current)
        .map_err(|_| "Invalid JSON.".to_string())?
    else {
        return Err("Invalid JSON.".to_string());
    };
    let mut touched = Vec::new();

    for (sec_name, sec_val) in partial_obj {
        let Some(Value::Object(schema_sec)) = schema.get(sec_name) else {
            return Err(format!("Invalid {sec_name}."));
        };
        let Value::Object(incoming_sec) = sec_val else {
            return Err(format!("Invalid {sec_name}."));
        };
        for (key_name, key_val) in incoming_sec {
            let Some(schema_val) = schema_sec.get(key_name) else {
                return Err(format!("Invalid {sec_name}.{key_name}."));
            };
            if !same_kind(schema_val, key_val) {
                return Err(format!("Invalid {sec_name}.{key_name}."));
            }
            let mut candidate = merged.clone();
            if let Some(Value::Object(cand_sec)) = candidate.get_mut(sec_name) {
                match (cand_sec.get_mut(key_name), key_val) {
                    (Some(Value::Object(cur)), Value::Object(inc)) => {
                        for (k, v) in inc {
                            cur.insert(k.clone(), v.clone());
                        }
                    }
                    _ => {
                        cand_sec.insert(key_name.clone(), key_val.clone());
                    }
                }
            }
            if try_deserialize_obj(&candidate).is_none() {
                return Err(format!("Invalid {sec_name}.{key_name}."));
            }
            merged = candidate;
            touched.push(format!("{sec_name}.{key_name}"));
        }
    }

    let Some(mut parsed) = try_deserialize_obj(&merged) else {
        return Err("Invalid JSON.".to_string());
    };
    let partial_sets_custom = partial_obj
        .get("performance")
        .and_then(Value::as_object)
        .is_some_and(|p| p.contains_key("custom"));
    let effective_json = effective.and_then(|e| serde_json::to_value(e).ok());
    let echoes_effective = |k: &str| {
        let Some((sec, key)) = k.split_once('.') else {
            return false;
        };
        let incoming = partial_obj.get(sec).and_then(|s| s.get(key));
        let now = effective_json.as_ref().and_then(|e| e.get(sec)).and_then(|s| s.get(key));
        incoming.is_some() && incoming == now
    };
    if !partial_sets_custom {
        for k in &touched {
            if br_contracts::performance::MODE_KEYS.contains(&k.as_str())
                && !echoes_effective(k)
                && !parsed.performance.custom.iter().any(|c| c == k)
            {
                parsed.performance.custom.push(k.clone());
            }
        }
    }
    let performance = parsed.performance.clone();
    parsed.performance.custom.retain(|k| {
        !br_contracts::performance::LIMIT_KEYS.contains(&k.as_str())
            || br_contracts::performance::own_limit(&performance, k) != 0
    });
    if let Some(mut bad) = SettingsStore::validate(&parsed) {
        if bad == "ipc.defaultResults"
            && !touched.iter().any(|t| t == bad)
            && touched.iter().any(|t| t == "ipc.maxResults")
        {
            bad = "ipc.maxResults";
        }
        return Err(format!("Invalid {bad}."));
    }
    Ok(parsed)
}

fn load_lenient(obj: &mut Map<String, Value>) -> (Settings, bool) {
    let mut changed = SettingsStore::migrate_hardware_080(obj);
    changed |= SettingsStore::migrate_legacy(obj);
    changed |= SettingsStore::migrate_nsfw_046(obj);
    changed |= SettingsStore::migrate_ocr_original_050(obj);
    changed |= SettingsStore::migrate_ipc_work_while_locked_060(obj);
    changed |= SettingsStore::migrate_bypass_080(obj);
    changed |= SettingsStore::keep_nsfw_level_080(obj);
    let Value::Object(schema) =
        serde_json::to_value(SettingsStore::defaults_for_unreadable()).expect("default settings serialize")
    else {
        return (SettingsStore::defaults_for_unreadable(), true);
    };
    let mut whole = schema.clone();
    let mut whole_changed = false;
    for (section, section_val) in obj.iter() {
        let (Some(Value::Object(schema_sec)), Value::Object(sec)) = (schema.get(section), section_val)
        else {
            whole_changed = true;
            continue;
        };
        for (key, value) in sec {
            if !schema_sec.contains_key(key) || value.is_null() {
                whole_changed = true;
                continue;
            }
            if let Some(Value::Object(w)) = whole.get_mut(section) {
                w.insert(key.clone(), value.clone());
            }
        }
    }
    if let Some(parsed) = try_deserialize_obj(&whole)
        && SettingsStore::validate(&parsed).is_none()
    {
        return (parsed, changed || whole_changed);
    }

    let mut merged = schema.clone();

    for (section, section_val) in obj.iter() {
        let Some(Value::Object(schema_sec)) = schema.get(section) else {
            changed = true;
            continue;
        };
        let Value::Object(sec) = section_val else {
            changed = true;
            continue;
        };
        for (key, value) in sec {
            if !schema_sec.contains_key(key) {
                changed = true;
                continue;
            }
            if value.is_null() {
                Log::warn(&format!("settings: {section}.{key} invalid, default kept"));
                changed = true;
                continue;
            }
            let mut candidate = merged.clone();
            if let Some(Value::Object(cand_sec)) = candidate.get_mut(section) {
                cand_sec.insert(key.clone(), value.clone());
            }
            let parsed = try_deserialize_obj(&candidate);
            let bad_self = parsed
                .as_ref()
                .and_then(SettingsStore::validate)
                .is_some_and(|bad| bad == format!("{section}.{key}"));
            if parsed.is_none() || bad_self {
                Log::warn(&format!("settings: {section}.{key} invalid, default kept"));
                changed = true;
                continue;
            }
            merged = candidate;
        }
    }

    let mut result = try_deserialize_obj(&merged).unwrap_or_else(SettingsStore::defaults_for_unreadable);
    for _ in 0..64 {
        let Some(bad) = SettingsStore::validate(&result) else {
            break;
        };
        Log::warn(&format!("settings: {bad} invalid, reset to default"));
        if let Some((sec, key)) = bad.split_once('.')
            && let Some(default_val) = schema.get(sec).and_then(|s| s.get(key))
            && let Some(Value::Object(merged_sec)) = merged.get_mut(sec)
        {
            if merged_sec.get(key) == Some(default_val) {
                if let Some(schema_sec) = schema.get(sec) {
                    merged.insert(sec.to_string(), schema_sec.clone());
                }
            } else {
                merged_sec.insert(key.to_string(), default_val.clone());
            }
        }
        result = try_deserialize_obj(&merged).unwrap_or_else(SettingsStore::defaults_for_unreadable);
        changed = true;
    }
    if SettingsStore::validate(&result).is_some() {
        Log::warn("settings: could not repair settings.json, defaults used");
        return (SettingsStore::defaults_for_unreadable(), true);
    }
    (result, changed)
}
