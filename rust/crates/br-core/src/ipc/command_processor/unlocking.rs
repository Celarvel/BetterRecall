// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Unlock, password, passphrase and recovery code.

use super::*;

impl CommandProcessor {
    pub(super) fn unlock(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let keys = &self.d.keys;
        let was_unlocked = self.d.agent.is_unlocked();
        let mut rewrap = false;
        let mut hello_fallback = false;
        let mut passphrase_checked = false;

        let uses_pw = self.uses_password();
        if !uses_pw {
            let _ = keys.reprobe_hello();
        }
        let key_needs = self.key_needs_passphrase();
        let key_prot_setting = self.settings().security.key_protection;
        let require_passphrase = !uses_pw
            && (key_needs
                || (keys.key_loaded()
                    && passphrase_in_effect(
                        keys.protection(),
                        &key_prot_setting,
                        self.hello_missing(),
                    )));

        let passphrase_try = !rest.is_empty()
            && (key_needs
                || (!uses_pw
                    && keys.key_loaded()
                    && keys.protection() == KeyVault::MODE_PASSPHRASE));
        if passphrase_try {
            let pass_wait = keys.passphrase_retry_after_seconds();
            if pass_wait > 0 {
                return Reply::err(&Self::err_too_many(pass_wait));
            }
        }
        if !rest.is_empty()
            && (key_needs || (!uses_pw && (!self.hello_missing() || !self.password_is_set())))
            && keys.would_set_passphrase()
            && !KeyVault::valid_new_passphrase(rest)
        {
            return Reply::err(Self::ERR_PASSPHRASE_RULE);
        }

        if key_needs {
            if !rest.is_empty() {
                if let Err(reply) = self.take_passphrase(rest) {
                    return reply;
                }
                self.d.agent.open_store_now();
                if self.d.agent.read_gate_locks() != s.gate_locks {
                    Log::info("unlock passphrase: BetterRecall was locked meanwhile and stays locked");
                    return Self::unlock_reply(false, None);
                }
                passphrase_checked = true;
                if uses_pw {
                    return self.open_verified(s, "unlock passphrase");
                }
            }
        } else if uses_pw && !(rest.is_empty() && !br_contracts::developer::effective_require_unlock(&self.settings())) {
            let check = self
                .d
                .password
                .as_ref()
                .map_or(PasswordCheck::NotSet, |pw| pw.verify(Some(rest)));
            match check {
                PasswordCheck::NotSet => {
                    Log::warn(
                        "unlock password file missing or damaged: trying Windows Hello instead",
                    );
                    let _ = keys.reprobe_hello();
                    hello_fallback = true;
                }
                PasswordCheck::Throttled => {
                    let wait = self
                        .d
                        .password
                        .as_ref()
                        .map_or(1, |p| p.retry_after_seconds().max(1));
                    return Reply::err(&Self::err_too_many(wait));
                }
                PasswordCheck::Wrong => {
                    self.audit(s, "unlock password", 0, "");
                    let wait = self
                        .d
                        .password
                        .as_ref()
                        .map_or(0, |p| p.retry_after_seconds());
                    return if wait > 0 {
                        Reply::err(&Self::err_too_many(wait))
                    } else {
                        Reply::err(Self::ERR_WRONG_PASSWORD)
                    };
                }
                PasswordCheck::Ok => {}
            }
            if !hello_fallback {
                self.set_stamp(&self.last_identity);
                return self.open_verified(s, "unlock password");
            }
        } else if !rest.is_empty() && keys.key_loaded() {
            if keys.protection() == KeyVault::MODE_PASSPHRASE {
                if let Err(reply) = self.take_passphrase(rest) {
                    return reply;
                }
                passphrase_checked = true;
            } else {
                rewrap = key_prot_setting == KeyVault::MODE_PASSPHRASE;
            }
        }

        // PRIVACY: with "Require unlock" off the agent answers without asking anybody, so that is no identity check.
        let asks_hello = br_contracts::developer::effective_require_unlock(&self.settings());
        let hello_res = self.d.agent.unlock_detailed(ct);
        if !hello_res.is_verified() {
            if hello_fallback {
                return Reply::err(Self::ERR_NO_PASSWORD);
            }
            if hello_res.is_unavailable() {
                keys.set_hello_unavailable();
            }
            if (br_contracts::developer::effective_require_unlock(&self.settings())
                || key_needs
                || (rest.is_empty() && !keys.key_loaded()))
                && (self.hello_missing() || hello_res.is_unavailable())
            {
                return self.hello_missing_unlock(s, rest, passphrase_checked, hello_res);
            }
            return Reply::err(hello_result_error(hello_res));
        }

        if rewrap && let Err(reply) = self.take_passphrase(rest) {
            return reply;
        }
        if hello_fallback {
            self.audit(s, "unlock hello (no password file)", 1, "");
        }
        self.unlocked_with_recovery.store(false, Ordering::Release);
        self.set_stamp(&self.last_unlock);
        if asks_hello {
            self.set_stamp(&self.last_identity);
        }

        if (key_needs || require_passphrase) && rest.is_empty() {
            if !was_unlocked && self.d.agent.is_unlocked() {
                self.d.agent.lock();
                self.set_stamp(&self.last_unlock);
            }
            return Self::unlock_reply(false, None);
        }
        let until = self.d.agent.get_status().unlocked_until;
        Self::unlock_reply(true, until)
    }

    pub(super) fn hello_missing_unlock(
        &self,
        s: &ClientSession,
        rest: &str,
        passphrase_checked: bool,
        hello_res: HelloVerifyResult,
    ) -> Reply {
        if passphrase_checked {
            return self.open_verified(s, "unlock passphrase");
        }
        let pw = self.d.password.as_deref();
        let pw_set = pw.is_some_and(UnlockPassword::is_set);
        if rest.is_empty() {
            self.set_stamp(&self.last_no_hello_purge);
            return if pw_set {
                Reply::err(Self::ERR_HELLO_MISSING)
            } else {
                match hello_res {
                    HelloVerifyResult::DisabledByPolicy => {
                        Reply::err(Self::ERR_HELLO_DISABLED_BY_POLICY)
                    }
                    HelloVerifyResult::DeviceNotPresent
                    | HelloVerifyResult::NotConfiguredForUser => {
                        Reply::err(Self::ERR_HELLO_NOT_CONFIGURED)
                    }
                    _ => Reply::err(Self::ERR_NO_PASSWORD),
                }
            };
        }
        if !pw_set
            && !self.uses_password()
            && self.d.keys.key_loaded()
            && self.d.keys.would_set_passphrase()
        {
            if let Err(reply) = self.take_passphrase(rest) {
                self.audit(s, "unlock passphrase (new)", 0, "");
                return reply;
            }
            return self.open_verified(s, "unlock passphrase (new, no Hello)");
        }
        let Some(pw) = pw.filter(|p| p.is_set()) else {
            return Reply::err(Self::ERR_NO_PASSWORD);
        };
        match pw.verify(Some(rest)) {
            PasswordCheck::NotSet => return Reply::err(Self::ERR_NO_PASSWORD),
            PasswordCheck::Throttled => {
                return Reply::err(&Self::err_too_many(pw.retry_after_seconds().max(1)));
            }
            PasswordCheck::Wrong => {
                self.audit(s, "unlock password", 0, "");
                let wait = pw.retry_after_seconds();
                return if wait > 0 {
                    Reply::err(&Self::err_too_many(wait))
                } else {
                    Reply::err(Self::ERR_WRONG_PASSWORD)
                };
            }
            PasswordCheck::Ok => {}
        }
        self.set_stamp(&self.last_identity);
        self.open_verified(s, "unlock password (no Hello)")
    }

    pub(super) fn unlock_reply(unlocked: bool, until: Option<DateTime<Utc>>) -> Reply {
        Reply::ok(CoreJson::to_string(&UnlockReply { unlocked, until }).unwrap())
    }

    pub(super) fn open_verified(&self, s: &ClientSession, what: &str) -> Reply {
        if !self.d.agent.open_read_gate_since(s.gate_locks) {
            Log::info(&format!("{what}: BetterRecall was locked meanwhile and stays locked"));
            return Self::unlock_reply(false, None);
        }
        self.unlocked_with_recovery.store(false, Ordering::Release);
        self.set_stamp(&self.last_unlock);
        self.audit(s, what, 1, "");
        let until = self.d.agent.get_status().unlocked_until;
        Self::unlock_reply(true, until)
    }

    pub(super) fn password_verb(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let pw = self.d.password.as_deref();
        let (sub, json) = split_verb(rest);
        match sub.to_ascii_lowercase().as_str() {
            "setup" if !json.is_empty() => self.password_setup(s, json),
            "reset" if !json.is_empty() => self.password_reset(s, json, ct),
            "" if json.is_empty() => Reply::ok(
                CoreJson::to_string(&br_contracts::PasswordStatus {
                    set: pw.is_some_and(UnlockPassword::is_set),
                    hello_available: self.d.keys.hello_available(),
                    retry_after_s: pw.map_or(0, UnlockPassword::retry_after_seconds),
                })
                .unwrap(),
            ),
            "set" | "clear" if !json.is_empty() => {
                let Some(pw) = pw else {
                    return Reply::err(Self::ERR_NO_PASSWORD);
                };
                let Ok(root) = serde_json::from_str::<Value>(json) else {
                    return Reply::err(Self::ERR_JSON);
                };
                if !root.is_object() {
                    return Reply::err(Self::ERR_JSON);
                }
                let clear = sub.eq_ignore_ascii_case("clear");
                if pw.is_set() {
                    match pw.verify(json_str(&root, "current")) {
                        PasswordCheck::Throttled => {
                            return Reply::err(&Self::err_too_many(
                                pw.retry_after_seconds().max(1),
                            ));
                        }
                        PasswordCheck::Wrong => {
                            self.audit(
                                s,
                                if clear {
                                    "password clear"
                                } else {
                                    "password set"
                                },
                                0,
                                "",
                            );
                            let wait = pw.retry_after_seconds();
                            return if wait > 0 {
                                Reply::err(&Self::err_too_many(wait))
                            } else {
                                Reply::err(Self::ERR_WRONG_PASSWORD)
                            };
                        }
                        PasswordCheck::Ok | PasswordCheck::NotSet => {}
                    }
                } else if clear {
                    return Reply::err(Self::ERR_NO_PASSWORD);
                } else if br_contracts::developer::effective_require_unlock(&self.settings())
                    && !self.d.agent.is_unlocked()
                    && (self.d.keys.hello_available() || !self.d.keys.hello_checked())
                {
                    return Reply::err(Self::ERR_UNLOCK_REQUIRED);
                }

                if clear {
                    let in_use = self.uses_password();
                    if in_use && !self.hello_missing() {
                        return Reply::err(Self::ERR_PASSWORD_IN_USE);
                    }
                    if let Err(e) = pw.clear() {
                        Log::warn_err("password clear failed", &e.to_string());
                        self.audit(s, "password clear", 0, "");
                        return Reply::err(Self::ERR_PASSWORD_REMOVE);
                    }
                    self.audit(s, "password clear", 1, "");
                    if in_use
                        && let Some(err) = self.d.settings.try_update(
                            &serde_json::json!({ "security": { "unlockMethod": "hello" } }),
                        )
                    {
                        Log::warn(&format!("password clear: unlock method not reset: {err}"));
                    }
                    return Reply::ok("null".to_string());
                }
                let Some(next) = json_str(&root, "new") else {
                    return Reply::err(Self::ERR_PASSWORD_RULE);
                };
                if !UnlockPassword::valid_new(next) {
                    return Reply::err(Self::ERR_PASSWORD_RULE);
                }
                if let Err(e) = pw.set(next) {
                    Log::warn_err("password set failed", &e.to_string());
                    self.audit(s, "password set", 0, "");
                    return Reply::err(Self::ERR_PASSWORD_SAVE);
                }
                self.audit(s, "password set", 1, "");
                Reply::ok("null".to_string())
            }
            _ => Reply::err(Self::USAGE_PASSWORD),
        }
    }

    pub(super) fn password_setup(&self, s: &ClientSession, json: &str) -> Reply {
        let Some(pw) = self.d.password.as_deref() else {
            return Reply::err(Self::ERR_NO_PASSWORD);
        };
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        if pw.is_set() {
            return Reply::err(Self::ERR_PASSWORD_ALREADY_SET);
        }
        if !self.hello_missing() {
            return Reply::err(Self::ERR_SETUP_NOT_NEEDED);
        }
        let Some(next) = json_str(&root, "new").filter(|n| UnlockPassword::valid_new(n)) else {
            return Reply::err(Self::ERR_PASSWORD_RULE);
        };
        if let Err(e) = pw.set(next) {
            Log::warn_err("password setup failed", &e.to_string());
            self.audit(s, "password setup", 0, "");
            return Reply::err(Self::ERR_PASSWORD_SAVE);
        }
        self.audit(s, "password setup", 1, "");
        if let Some(err) = self
            .d
            .settings
            .try_update(&serde_json::json!({ "security": { "unlockMethod": "password" } }))
        {
            Log::warn(&format!(
                "password setup: unlock method not switched: {err}"
            ));
        }
        self.finish_password_unlock(s, "unlock password (setup)")
    }

    pub(super) fn password_reset(&self, s: &ClientSession, json: &str, ct: &CancelToken) -> Reply {
        let Some(pw) = self.d.password.as_deref() else {
            return Reply::err(Self::ERR_NO_PASSWORD);
        };
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        let Some(next) = json_str(&root, "new").filter(|n| UnlockPassword::valid_new(n)) else {
            return Reply::err(Self::ERR_PASSWORD_RULE);
        };
        let keys = &self.d.keys;
        let by_code = json_str(&root, "code");
        if let Some(code) = by_code {
            match keys.has_recovery_code() {
                Ok(true) => {}
                Ok(false) => return Reply::err(Self::ERR_NO_RECOVERY_CODE),
                Err(e) => return Self::key_file_error("password reset: recovery code check failed", &e),
            }
            let wait = keys.recovery_retry_after_seconds();
            if wait > 0 {
                return Reply::err(&Self::err_too_many(wait));
            }
            match keys.check_recovery_code(code) {
                Ok(true) => {}
                Ok(false) => {
                    self.audit(s, "password reset", 0, "");
                    let after = keys.recovery_retry_after_seconds();
                    return if after > 0 {
                        Reply::err(&Self::err_too_many(after))
                    } else {
                        Reply::err(Self::ERR_WRONG_RECOVERY_CODE)
                    };
                }
                Err(e) => {
                    self.audit(s, "password reset", 0, "");
                    return Self::key_file_error("password reset: recovery code check failed", &e);
                }
            }
        } else {
            if !keys.hello_available() {
                return Reply::err(Self::ERR_HELLO_NOT_CONFIGURED);
            }
            let res = self.d.agent.verify_user(ct);
            if !res.is_verified() {
                self.audit(s, "password reset", 0, "");
                return Reply::err(hello_result_error(res));
            }
        }
        if let Err(e) = pw.set(next) {
            Log::warn_err("password reset failed", &e.to_string());
            self.audit(s, "password reset", 0, "");
            return Reply::err(Self::ERR_PASSWORD_SAVE);
        }
        self.audit(
            s,
            if by_code.is_some() {
                "password reset (recovery code)"
            } else {
                "password reset (Windows Hello)"
            },
            1,
            "",
        );
        self.finish_password_unlock(s, "unlock password (reset)")
    }

    pub(super) fn finish_password_unlock(&self, s: &ClientSession, what: &str) -> Reply {
        if self.key_needs_passphrase() || !self.d.keys.key_loaded() {
            return Self::unlock_reply(false, None);
        }
        self.open_verified(s, what)
    }

    pub(super) fn passphrase_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        let (sub, json) = split_verb(rest);
        let sub_lc = sub.to_ascii_lowercase();
        if (sub_lc != "verify" && sub_lc != "rescue") || json.is_empty() {
            return Reply::err(Self::USAGE_PASSPHRASE);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        if !root.is_object() {
            return Reply::err(Self::ERR_JSON);
        }
        let Some(pass) = json_str(&root, "passphrase") else {
            return Reply::err(Self::USAGE_PASSPHRASE);
        };
        let keys = &self.d.keys;
        if sub_lc == "rescue" {
            if let Some(locked) = self.lock_error_for(s) {
                return Reply::err(locked);
            }
            if !keys.key_loaded() {
                return Reply::err(Self::ERR_NOT_OPEN);
            }
            // PRIVACY: a new passphrase can shut the owner out, so it needs the presence check; only a key the TPM refuses to give back may be saved without one, and only when no unlock password could be asked, because the user can delete a named TPM key.
            if (self.password_is_set() || !keys.tpm_key_lost()) && !self.fresh_presence() {
                return Reply::err(Self::ERR_PRESENCE_REQUIRED);
            }
            // PRIVACY: this sets the first passphrase only; replacing one goes through settings set, which asks for the old passphrase.
            if keys.protection() == KeyVault::MODE_PASSPHRASE {
                return Reply::err(Self::ERR_PASSPHRASE_NEEDED);
            }
            if !KeyVault::valid_new_passphrase(pass) {
                return Reply::err(Self::ERR_PASSPHRASE_RULE);
            }
            if let Err(e) = keys.rewrap_to_passphrase(pass) {
                self.audit(s, "passphrase rescue", 0, "");
                return Self::key_file_error("passphrase rescue failed", &e);
            }
            let patch = serde_json::json!({ "security": { "keyProtection": "passphrase" } });
            if let Some(e) = self.d.settings.try_update(&patch) {
                Log::warn_err("passphrase rescue: keyProtection not saved", &e);
            }
            self.d.agent.on_warnings_changed();
            self.audit(s, "passphrase rescue", 1, "");
            return Reply::ok("null".to_string());
        }

        let wait = keys.passphrase_retry_after_seconds();
        if wait > 0 {
            return Reply::err(&Self::err_too_many(wait));
        }
        if !keys.key_loaded() {
            return Reply::err(Self::ERR_NOT_OPEN);
        }
        if keys.protection() != KeyVault::MODE_PASSPHRASE {
            return Reply::ok("null".to_string());
        }
        // LOCK: read before the slow check, so a lock while it runs ends the permission it gives.
        let epoch = self.pipe_lock_epoch.load(Ordering::SeqCst);
        if let Err(reply) = self.take_passphrase(pass) {
            self.audit(s, "unlock passphrase", 0, "");
            let after = keys.passphrase_retry_after_seconds();
            return if after > 0 { Reply::err(&Self::err_too_many(after)) } else { reply };
        }
        // PRIVACY: the typed passphrase confirms one change of the key protection to the value named with it, once, within 60 seconds.
        if let Some(to) = json_str(&root, "keyProtection") {
            *self.leave_passphrase.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(LeavePassphrase { to: to.to_string(), at: self.monotonic_now(), epoch });
        }
        self.audit(s, "unlock passphrase", 1, "");
        Reply::ok("null".to_string())
    }

    pub(super) fn take_passphrase(&self, passphrase: &str) -> Result<(), Reply> {
        match self.d.keys.try_unlock_with_passphrase(passphrase) {
            Ok(true) => Ok(()),
            Ok(false) => Err(Reply::err(Self::ERR_WRONG_PASSPHRASE)),
            Err(e) => Err(Self::key_file_error("passphrase unlock failed", &e)),
        }
    }

    pub(super) fn key_file_error(what: &str, e: &CryptoError) -> Reply {
        Log::warn_err(what, &e.to_string());
        Reply::err(match e {
            CryptoError::EarlierKey => Self::ERR_EARLIER_RECOVERY_CODE,
            CryptoError::Io(e) if Self::disk_full(e) => Self::ERR_KEY_FILE_WRITE,
            CryptoError::Io(e) if e.kind() == std::io::ErrorKind::Other => Self::ERR_INTERNAL,
            CryptoError::Io(_) => Self::ERR_RECOVERY_BUSY,
            _ => Self::ERR_INTERNAL,
        })
    }

    pub(super) fn recovery_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        let keys = &self.d.keys;
        let (sub, arg) = split_verb(rest);
        match sub.to_ascii_lowercase().as_str() {
            "" if arg.is_empty() => match keys.has_recovery_code() {
                Ok(set) => Reply::ok(
                    CoreJson::to_string(&RecoveryStatus {
                        set,
                        retry_after_s: keys.recovery_retry_after_seconds(),
                    })
                    .unwrap(),
                ),
                Err(e) => Self::key_file_error("recovery status not read", &e),
            },
            "create" if arg.is_empty() => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if !keys.key_loaded() {
                    return Reply::err(Self::ERR_NOT_OPEN);
                }
                if !self.fresh_presence() {
                    return Reply::err(Self::ERR_PRESENCE_REQUIRED);
                }
                match keys.create_recovery_code() {
                    Ok(code) => {
                        self.audit(s, "recovery create", 1, "");
                        Reply::ok(CoreJson::to_string(&RecoveryCodeReply { code }).unwrap())
                    }
                    Err(e) => {
                        Log::warn_err("recovery create failed", &e.to_string());
                        self.audit(s, "recovery create", 0, "");
                        Reply::err(Self::ERR_INTERNAL)
                    }
                }
            }
            "remove" if arg.is_empty() => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if !self.fresh_presence() {
                    return Reply::err(Self::ERR_PRESENCE_REQUIRED);
                }
                match keys.remove_recovery_code() {
                    Ok(()) => {
                        self.audit(s, "recovery remove", 1, "");
                        Reply::ok("null".to_string())
                    }
                    Err(e) => {
                        Log::warn_err("recovery remove failed", &e.to_string());
                        self.audit(s, "recovery remove", 0, "");
                        Reply::err(Self::ERR_INTERNAL)
                    }
                }
            }
            "unlock" if !arg.is_empty() => {
                let Ok(root) = serde_json::from_str::<Value>(arg) else {
                    return Reply::err(Self::ERR_JSON);
                };
                if !root.is_object() {
                    return Reply::err(Self::ERR_JSON);
                }
                let Some(code) = json_str(&root, "code") else {
                    return Reply::err(Self::USAGE_RECOVERY);
                };
                match keys.has_recovery_code() {
                    Ok(true) => {}
                    Ok(false) => return Reply::err(Self::ERR_NO_RECOVERY_CODE),
                    Err(e) => return Self::key_file_error("recovery unlock failed", &e),
                }
                let wait = keys.recovery_retry_after_seconds();
                if wait > 0 {
                    return Reply::err(&Self::err_too_many(wait));
                }
                match keys.unlock_with_recovery_code(code) {
                    Ok(true) => {
                        self.d.agent.on_key_recovered();
                        let reply = self.open_verified(s, "recovery unlock");
                        self.unlocked_with_recovery.store(true, Ordering::Release);
                        reply
                    }
                    Ok(false) => {
                        self.audit(s, "recovery unlock", 0, "");
                        let after = keys.recovery_retry_after_seconds();
                        if after > 0 {
                            Reply::err(&Self::err_too_many(after))
                        } else {
                            Reply::err(Self::ERR_WRONG_RECOVERY_CODE)
                        }
                    }
                    Err(e) => {
                        self.audit(s, "recovery unlock", 0, "");
                        Self::key_file_error("recovery unlock failed", &e)
                    }
                }
            }
            _ => Reply::err(Self::USAGE_RECOVERY),
        }
    }

    pub(super) fn key_protection_error(&self, root: &Value) -> Option<&'static str> {
        let sec = root.get("security").and_then(Value::as_object)?;
        let protection = sec.get("keyProtection").and_then(Value::as_str);
        let method = sec.get("unlockMethod").and_then(Value::as_str);
        if protection.is_none() && method.is_none() {
            return None;
        }
        let s = self.settings();
        let file_mode = self.d.keys.protection();
        let next_prot = protection.unwrap_or(&s.security.key_protection);
        let next_method = method.unwrap_or(&s.security.unlock_method);
        if next_prot == KeyVault::MODE_PASSPHRASE
            && next_method == "password"
            && file_mode != KeyVault::MODE_PASSPHRASE
        {
            return Some(Self::ERR_PASSPHRASE_FIRST);
        }
        if next_prot == KeyVault::MODE_PASSPHRASE
            && next_method == "hello"
            && self.hello_missing()
            && file_mode != KeyVault::MODE_PASSPHRASE
        {
            return Some(Self::ERR_PASSPHRASE_NEEDS_HELLO);
        }
        if let Some(to) = self.leaves_passphrase(root)
            && !self.passphrase_typed_for(to, false)
        {
            return Some(Self::ERR_PASSPHRASE_NEEDED);
        }
        None
    }

    // PRIVACY: after an unlock with the recovery code the passphrase counts as forgotten, and the presence check confirms the change instead.
    pub(super) fn leaves_passphrase<'a>(&self, root: &'a Value) -> Option<&'a str> {
        let to = root.get("security")?.get("keyProtection")?.as_str()?;
        let leaves = to != KeyVault::MODE_PASSPHRASE
            && to != self.settings().security.key_protection
            && self.d.keys.protection() == KeyVault::MODE_PASSPHRASE
            && self.d.keys.key_loaded()
            && !self.unlocked_with_recovery.load(Ordering::Acquire);
        leaves.then_some(to)
    }

    pub(super) fn passphrase_typed_for(&self, to: &str, use_up: bool) -> bool {
        let mut slot = self.leave_passphrase.lock().unwrap_or_else(|e| e.into_inner());
        let ok = slot.as_ref().is_some_and(|g| {
            g.to == to
                && g.epoch == self.pipe_lock_epoch.load(Ordering::SeqCst)
                && self.monotonic_now().saturating_duration_since(g.at) <= Duration::from_secs(60)
        });
        if use_up {
            *slot = None;
        }
        ok
    }
}
