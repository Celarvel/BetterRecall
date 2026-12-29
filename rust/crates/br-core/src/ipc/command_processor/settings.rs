// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Settings and performance verbs.

use super::*;

impl CommandProcessor {
    pub(super) fn turns_audio_on(current: &br_contracts::Settings, merged: &br_contracts::Settings) -> bool {
        (merged.audio.system && !current.audio.system) || (merged.audio.mic && !current.audio.mic)
    }

    pub(super) fn performance_verb(&self, args: &[&str]) -> Reply {
        match args {
            ["estimate"] => {}
            ["models"] => {
                let measured = self.d.agent.model_measurements().unwrap_or_default();
                return Reply::ok(CoreJson::to_string(&measured).unwrap());
            }
            ["check-again"] => {
                return match self.d.agent.forget_measurements() {
                    Ok(()) => Reply::ok("null".to_string()),
                    Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                    Err(_) => Reply::err("Not supported."),
                };
            }
            _ => return Reply::err("Usage: performance estimate|models|check-again"),
        }
        let since_ms = (Utc::now() - ChronoDuration::hours(24)).timestamp_millis();
        let recent = (self.d.store)()
            .and_then(|st| st.recent_bytes(since_ms).ok())
            .unwrap_or_default();
        let stored = self.d.settings.current();
        let eff = self.d.settings.effective_of(&stored);
        let mut per_mode = serde_json::Map::new();
        for mode in br_contracts::performance::PerfMode::ALL {
            if let Some(bytes) = br_contracts::performance::estimate_per_day(&recent, &eff, mode) {
                per_mode.insert(
                    mode.as_str().to_string(),
                    Value::Number(serde_json::Number::from(bytes)),
                );
            }
        }
        let hwcheck_weak = self
            .d
            .home
            .as_ref()
            .map(|h| DataPaths::hwcheck_cache(h))
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| {
                serde_json::from_slice::<br_contracts::performance::HwCheckVerdict>(&b).ok()
            })
            .is_some_and(|v| v.weak);
        let bench_duty = self.load_report().and_then(|rep| {
            let inf = rep.inference.as_ref()?;
            let dev = inf
                .devices
                .iter()
                .filter(|d| {
                    d.ok && d.image_ms > 0.0
                        && d.device == inf.chosen
                        && (inf.chosen_adapter.is_none() || d.adapter == inf.chosen_adapter)
                })
                .find(|d| d.model.as_deref() == Some("embeddinggemma-2"))
                .or_else(|| {
                    inf.devices.iter().find(|d| {
                        d.ok && d.image_ms > 0.0
                            && d.device == inf.chosen
                            && (inf.chosen_adapter.is_none() || d.adapter == inf.chosen_adapter)
                    })
                })?;
            let kps = Recommender::expected_keyframes_per_second(
                Recommender::captured_monitors(&rep.hardware, &eff),
                eff.capture.interval_ms,
            );
            Some(Recommender::duty(dev.image_ms, kps))
        });
        let payload = serde_json::json!({
            "perMode": per_mode,
            "hours": recent.hours_covered,
            "captures": recent.captures,
            "hwcheckWeak": hwcheck_weak,
            "benchDuty": bench_duty,
        });
        Reply::ok(CoreJson::to_string(&payload).unwrap())
    }

    pub(super) fn settings_verb(&self, session: &ClientSession, rest: &str) -> Reply {
        let (sub, json) = split_verb(rest);
        match sub.to_ascii_lowercase().as_str() {
            "get" if json.is_empty() => Reply::ok(CoreJson::to_string(&self.settings()).unwrap()),
            "effective" if json.is_empty() => {
                let stored = self.d.settings.current();
                let ctx = self.d.settings.perf_context();
                let eff = self.d.settings.effective_of(&stored);
                let active = br_contracts::performance::active_mode(&stored.performance, &ctx);
                let mut sources = serde_json::Map::new();
                for (k, _v, src) in br_contracts::performance::sources(&stored, &eff, &ctx) {
                    sources.insert(k, Value::String(src.api_str()));
                }
                let payload = serde_json::json!({
                    "settings": eff,
                    "sources": sources,
                    "activeMode": active.as_str(),
                    "onBattery": ctx.on_battery,
                    "hasBattery": ctx.has_battery,
                });
                Reply::ok(CoreJson::to_string(&payload).unwrap())
            }
            "reset" if json.is_empty() => {
                if self.d.settings.load_error().is_none() {
                    return Reply::err(
                        if self.lock_error(PipeKind::Ui) == Some(Self::ERR_LOCKED) {
                            Self::ERR_LOCKED
                        } else {
                            Self::ERR_NOTHING_TO_RESET
                        },
                    );
                }
                match self.d.settings.reset_unreadable() {
                    Ok(true) => {
                        self.audit(session, "settings reset", 1, "");
                        Reply::ok(CoreJson::to_string(&self.settings()).unwrap())
                    }
                    Ok(false) => Reply::err(Self::ERR_NOTHING_TO_RESET),
                    Err(e) => Reply::err(&e.to_string()),
                }
            }
            "set" if !json.is_empty() => {
                let Ok(root) = serde_json::from_str::<Value>(json) else {
                    return Reply::err(Self::ERR_JSON);
                };
                if let Some(locked) = self.lock_error(PipeKind::Ui)
                    && Self::touches_guarded_settings(&root)
                    && !(self.no_unlock_path() && only_unlock_method(&root))
                {
                    return Reply::err(locked);
                }
                if let Some(sec) = root.get("security")
                    && json_str(sec, "unlockMethod") == Some("password")
                    && !self.d.password.as_ref().is_some_and(|p| p.is_set())
                {
                    return Reply::err(Self::ERR_NO_PASSWORD);
                }
                if let Some(key_err) = self.key_protection_error(&root) {
                    return Reply::err(key_err);
                }
                let (current, merged) = match self.d.settings.preview_update(&root) {
                    Ok(pair) => pair,
                    Err(err) => return Reply::err(&err),
                };
                if Self::turns_audio_on(&current, &merged) && !self.d.agent.audio_models_ready() {
                    return Reply::err(Self::ERR_AUDIO_MODELS);
                }
                let mut weakened = br_contracts::weakened_keys(&current, &merged);
                let proven = weakened.contains(&br_contracts::LOCAL_CHECKED_MODEL) && self.proven_local(&merged);
                if proven {
                    weakened.retain(|&k| k != br_contracts::LOCAL_CHECKED_MODEL);
                }
                let leaves = self.leaves_passphrase(&root);
                let mut ask = weakened.clone();
                ask.retain(|&k| {
                    !(k == br_contracts::KEY_PROTECTION && leaves.is_some())
                        && !(k == br_contracts::UNLOCK_METHOD && self.no_unlock_path())
                });
                if !ask.is_empty() && !self.fresh_presence() {
                    return Reply::err(&Self::err_presence_required(&ask));
                }
                if let Some(err) = self.new_reader_error(&current, &merged) {
                    return Reply::err(&err);
                }
                if let Some(to) = leaves
                    && !self.passphrase_typed_for(to, true)
                {
                    return Reply::err(Self::ERR_PASSPHRASE_NEEDED);
                }
                let old_dev_active = br_contracts::developer::active(&current);
                if let Some(err) = self.d.settings.try_update(&root) {
                    return Reply::err(&err);
                }
                let s = self.settings();
                self.after_settings_change(session, &current, &s, &weakened);
                if proven {
                    self.confirm_guarded(&s, &[br_contracts::LOCAL_CHECKED_MODEL]);
                }
                let new_dev_active = br_contracts::developer::active(&s);
                if new_dev_active != old_dev_active {
                    let event = if new_dev_active {
                        "developer mode on"
                    } else {
                        "developer mode off"
                    };
                    self.audit(session, event, 1, "");
                    if let Some(ref home) = self.d.home
                        && let Err(e) = crate::privacy_log::append(home, self.now(), event, &[])
                    {
                        Log::warn_err("privacy.log append failed", &e.to_string());
                    }
                }
                if !s.privacy.search_history
                    && let Some(st) = (self.d.store)()
                    && let Err(e) = st.delete_history(None)
                {
                    Log::warn_err("history clear failed", &e.to_string());
                }
                if !s.ai.chat_history
                    && !self.is_locked(PipeKind::Ui)
                    && let Some(st) = (self.d.store)()
                    && let Err(e) = st.delete_chats(None)
                {
                    Log::warn_err("chat clear failed", &e.to_string());
                }
                Reply::ok(CoreJson::to_string(&s).unwrap())
            }
            _ => Reply::err(Self::USAGE_SETTINGS),
        }
    }
}
