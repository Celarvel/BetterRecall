// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Presence, bypass and consent.

use super::*;

impl CommandProcessor {
    pub fn touches_guarded_settings(root: &Value) -> bool {
        let Some(obj) = root.as_object() else {
            return false;
        };
        for (g_name, g_val) in obj {
            if Self::GUARDED_SETTING_GROUPS.contains(&g_name.as_str()) {
                return true;
            }
            if let Some(sub) = g_val.as_object() {
                for k_name in sub.keys() {
                    if Self::GUARDED_SETTING_KEYS
                        .iter()
                        .any(|&(g, k)| g == g_name && k == k_name)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(super) fn set_stamp(&self, m: &EpochStamp) {
        let epoch = self.pipe_lock_epoch.load(Ordering::SeqCst);
        *m.lock().unwrap_or_else(|e| e.into_inner()) = (Some(self.monotonic_now()), epoch);
    }

    // PRIVACY: presence, unlock and token ages use the monotonic clock, so setting the PC clock back never makes an old check count as new.
    pub(super) fn recent(&self, m: &EpochStamp) -> bool {
        let (at, epoch) = *m.lock().unwrap_or_else(|e| e.into_inner());
        epoch == self.pipe_lock_epoch.load(Ordering::SeqCst)
            && at.is_some_and(|at| {
                self.monotonic_now().saturating_duration_since(at) <= Duration::from_secs(60)
            })
    }

    pub(super) fn fresh_presence(&self) -> bool {
        if br_contracts::developer::active(&self.settings()) {
            return true;
        }
        self.recent(&self.last_unlock) || self.recent(&self.last_presence)
    }

    pub(super) fn end_all_bypass(&self) {
        self.d.settings.bypass().end_all();
        if let Err(e) = self.d.settings.end_bypass(&BypassFeature::ALL, (self.d.store)().as_deref()) {
            Log::warn_err("bypass: end not saved, tried again", &e);
        }
    }

    pub(super) fn hello_works(&self) -> bool {
        let keys = &self.d.keys;
        keys.hello_available() || (!keys.hello_checked() && keys.reprobe_hello())
    }

    pub(super) fn can_check_identity(&self) -> bool {
        self.password_is_set() || self.hello_works()
    }

    // PRIVACY: a real Windows Hello or password check in the last 60 seconds. Developer Mode and a PC without either method do not count.
    pub(super) fn identity_error(&self, key: &'static str) -> Option<String> {
        if !self.can_check_identity() {
            return Some(Self::ERR_NO_METHOD.to_string());
        }
        (!self.recent(&self.last_identity)).then(|| Self::err_presence_required(&[key]))
    }

    // PRIVACY: a listed reader is never asked about again. ipc.allowClients only limits who may connect.
    pub(super) fn new_reader_error(&self, old: &Settings, new: &Settings) -> Option<String> {
        let added = new.ipc.read_clients.iter().any(|c| !old.ipc.read_clients.contains(c));
        if added { self.identity_error("ipc.readClients") } else { None }
    }

    pub(super) fn bypass_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        let rest = rest.trim();
        if rest.is_empty() {
            return self.bypass_reply();
        }
        if rest.starts_with('{') {
            return self.bypass_start(s, rest);
        }
        let (sub, what) = split_verb(rest);
        if sub.eq_ignore_ascii_case("end") && !what.trim().is_empty() {
            if !self.d.settings.bypass().end_program_row(what.trim()) {
                return Reply::err("That approval has ended already.");
            }
            self.audit(s, "bypass off program", 1, "");
            self.d.agent.on_warnings_changed();
            return self.bypass_reply();
        }
        if !sub.eq_ignore_ascii_case("off") {
            return Reply::err(Self::USAGE_BYPASS);
        }
        let features = match what.trim() {
            "" | "all" => {
                self.d.settings.bypass().end_all();
                BypassFeature::ALL.to_vec()
            }
            list => {
                let ids: Vec<String> = list.split(',').map(|i| i.trim().to_string()).collect();
                match parse_bypass_features(&ids) {
                    Some(f) => f,
                    None => return Reply::err(Self::USAGE_BYPASS),
                }
            }
        };
        let saved = self.d.settings.end_bypass(&features, (self.d.store)().as_deref());
        self.audit(s, &format!("bypass off {}", bypass_ids(&features)), 1, "");
        self.d.agent.on_warnings_changed();
        match saved {
            Ok(()) => self.bypass_reply(),
            Err(e) => {
                Log::warn_err("bypass: end not saved, tried again", &e);
                Reply::err(Self::ERR_BYPASS_END_NOT_SAVED)
            }
        }
    }

    pub(super) fn bypass_reply(&self) -> Reply {
        let state = BypassState {
            active: self.d.settings.bypass().active(),
            programs: self.d.settings.bypass().programs(),
            can_turn_on: self.can_check_identity(),
            minutes: BYPASS_MINUTES.to_vec(),
            long_from_minutes: BYPASS_LONG_FROM_MINUTES,
        };
        Reply::ok(CoreJson::to_string(&state).unwrap())
    }

    // PRIVACY: UI pipe only, unlocked, with a real identity check of the last 60 seconds in the same lock epoch, and a second yes for long times.
    pub(super) fn bypass_start(&self, s: &ClientSession, json: &str) -> Reply {
        let Ok(req) = serde_json::from_str::<BypassRequest>(json) else {
            return Reply::err(Self::USAGE_BYPASS);
        };
        let Some(features) = parse_bypass_features(&req.features) else {
            return Reply::err(Self::USAGE_BYPASS);
        };
        if !bypass_minutes_ok(req.minutes) {
            return Reply::err("Invalid minutes.");
        }
        if let Some(locked) = self.lock_error(PipeKind::Ui) {
            return Reply::err(locked);
        }
        if bypass_is_long(req.minutes) && !req.long_confirmed {
            return Reply::err(Self::ERR_BYPASS_LONG);
        }
        let settings = &self.d.settings;
        let epoch = settings.bypass().epoch();
        if let Some(err) = self.identity_error(BYPASS_KEY) {
            return Reply::err(&err);
        }
        if !settings.bypass().loaded()
            && let Some(ref home) = self.d.home
        {
            let db = (self.d.store)();
            crate::settings_guard::SettingsGuard::settle_bypass(home, &self.d.keys, settings, db.as_deref());
        }
        let before = self.settings();
        if let Err(e) = settings.turn_bypass_on(&features, req.minutes, epoch, BypassToken::identity_checked()) {
            return Reply::err(&e);
        }
        let how_long = match req.minutes {
            BYPASS_FOREVER => UNTIL_OFF.to_string(),
            m => format!("{m} min"),
        };
        self.audit(s, &format!("bypass on {} {how_long}", bypass_ids(&features)), 1, "");
        self.after_settings_change(s, &before, &self.settings(), &[BYPASS_KEY]);
        self.forget_bypass_ends(&features, epoch);
        self.d.agent.on_warnings_changed();
        self.bypass_reply()
    }

    pub(super) fn forget_bypass_ends(&self, features: &[BypassFeature], epoch: u64) {
        let (Some(home), Some(db)) = (&self.d.home, (self.d.store)()) else {
            return;
        };
        let signed = crate::settings_guard::bypass_signed(home, &self.d.keys, &self.d.settings, &db, features);
        if !signed || !self.d.settings.forget_bypass_ends(features, &db, epoch) {
            Log::warn("bypass: older ends kept, it may be off after a restart");
        }
    }

    // PRIVACY: confirm-presence is accepted only over the trusted UI pipe and gates weakening privacy settings for 60 seconds.
    pub(super) fn confirm_presence_verb(
        &self,
        s: &ClientSession,
        rest: &str,
        ct: &CancelToken,
    ) -> Reply {
        if s.kind != PipeKind::Ui {
            return Reply::err("Unknown command 'confirm-presence'.");
        }
        if !rest.is_empty() {
            let Some(pw) = self.d.password.as_deref() else {
                return Reply::err(Self::ERR_NO_PASSWORD);
            };
            match pw.verify(Some(rest)) {
                PasswordCheck::NotSet => return Reply::err(Self::ERR_NO_PASSWORD),
                PasswordCheck::Throttled => {
                    return Reply::err(&Self::err_too_many(pw.retry_after_seconds().max(1)));
                }
                PasswordCheck::Wrong => {
                    self.audit(s, "confirm-presence password", 0, "");
                    let wait = pw.retry_after_seconds();
                    return if wait > 0 {
                        Reply::err(&Self::err_too_many(wait))
                    } else {
                        Reply::err(Self::ERR_WRONG_PASSWORD)
                    };
                }
                PasswordCheck::Ok => {
                    if ct.is_cancelled() {
                        self.audit(s, "confirm-presence password", 0, "");
                        return Reply::err(Self::ERR_UNLOCK_CANCELLED);
                    }
                    self.set_stamp(&self.last_presence);
                    self.set_stamp(&self.last_identity);
                    self.audit(s, "confirm-presence password", 1, "");
                    return Reply::ok("null".to_string());
                }
            }
        }

        if self.d.keys.hello_available() || !self.d.keys.hello_checked() {
            let res = self
                .d
                .agent
                .verify_user_message(Self::PRESENCE_HELLO_MESSAGE, ct);
            // PRIVACY: a check whose dialog was closed in the meantime confirms nothing.
            if ct.is_cancelled() {
                self.audit(s, "confirm-presence hello", 0, "");
                return Reply::err(Self::ERR_UNLOCK_CANCELLED);
            }
            if res.is_verified() {
                self.set_stamp(&self.last_presence);
                self.set_stamp(&self.last_identity);
                self.audit(s, "confirm-presence hello", 1, "");
                return Reply::ok("null".to_string());
            }
            if res.is_unavailable() {
                self.d.keys.set_hello_unavailable();
            } else {
                self.audit(s, "confirm-presence hello", 0, "");
                return Reply::err(hello_result_error(res));
            }
        }

        if self.password_is_set() {
            return Reply::err(Self::ERR_HELLO_MISSING);
        }
        if self.d.agent.is_unlocked() && !self.key_needs_passphrase() {
            self.set_stamp(&self.last_presence);
            Log::info(
                "confirm-presence: no Hello or password on this PC; accepted from unlocked UI pipe",
            );
            self.audit(s, "confirm-presence (no method)", 1, "");
            return Reply::ok("null".to_string());
        }
        Reply::err(Self::ERR_LOCKED)
    }

    pub(super) fn consent_verb(&self, s: &ClientSession) -> Reply {
        if self.d.settings.load_error().is_some() {
            return Reply::err(SettingsStore::ERR_UNREADABLE);
        }
        if !self.fresh_presence() {
            if self.d.keys.hello_available() || self.password_is_set() {
                return Reply::err(Self::ERR_PRESENCE_REQUIRED);
            }
            Log::info("consent without presence: no Hello or password on this PC");
        }
        self.d.agent.consent();
        let now = self.settings();
        if now.capture.consented {
            self.confirm_guarded(&now, &["capture.consented"]);
        }
        self.audit(s, "settings privacy consent", 1, "");
        if let Some(ref home) = self.d.home
            && let Err(e) = crate::privacy_log::append(home, self.now(), "consent", &[])
        {
            Log::warn_err("privacy.log append failed", &e.to_string());
        }
        Reply::ok("null".to_string())
    }
}
