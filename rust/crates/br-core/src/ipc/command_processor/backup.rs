// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The `backup` verb of the UI pipe. The public and the MCP pipe do not know it.

use std::sync::Arc;

use br_contracts::backup::{BackupMade, RestoreRequest};
use serde_json::Value;
use zeroize::Zeroizing;

use super::{ClientSession, CommandProcessor, PipeKind, Reply, json_str, split_verb};
use crate::backup::BackupError;
use crate::backup::service::BackupService;
use crate::cancel::CancelToken;
use crate::core_json::CoreJson;
use crate::log::Log;

const KEY: &str = "backup";

impl CommandProcessor {
    pub const USAGE_BACKUP: &'static str =
        "Usage: backup [password|check-password|password-remove|folder|every|now|cancel|read|restore|undo|forget|password-noted|rules-noted|recovery-noted|seen|restart]";

    pub fn set_backup(&self, b: Arc<BackupService>) {
        let _ = self.backup.set(b);
    }

    // PRIVACY: a new password, folder or interval, a backup by hand and a restore need a real identity check, or any program that reached this pipe could carry the whole history away under a password of its own.
    pub(super) fn backup_verb(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let Some(b) = self.backup.get() else {
            return Reply::err(Self::ERR_NOT_OPEN);
        };
        let (sub, arg) = split_verb(rest);
        let sub = sub.to_ascii_lowercase();
        let locked = self.lock_error(PipeKind::Ui);
        let json = Zeroizing::new(arg.to_string());
        let text = |name: &str| {
            serde_json::from_str::<Value>(&json)
                .ok()
                .and_then(|v| json_str(&v, name).map(|t| Zeroizing::new(t.to_string())))
        };
        if matches!(sub.as_str(), "password" | "check-password" | "password-remove" | "folder" | "every" | "now")
            && let Some(e) = locked
        {
            return Reply::err(e);
        }
        let guard = |needed: bool| if needed { self.identity_error(KEY) } else { None };
        let res = match sub.as_str() {
            "" => return self.backup_reply(b),
            "password" => {
                let Some(pw) = text("password") else {
                    return Reply::err(Self::USAGE_BACKUP);
                };
                if let Some(e) = guard(true) {
                    return Reply::err(&e);
                }
                b.set_password(&pw)
            }
            "check-password" => {
                let Some(pw) = text("password") else {
                    return Reply::err(Self::USAGE_BACKUP);
                };
                match b.check_password(&pw) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(BackupError::WrongPassword),
                    Err(e) => Err(e),
                }
            }
            "password-remove" => b.remove_password(),
            "folder" => {
                let Some(folder) = text("folder") else {
                    return Reply::err(Self::USAGE_BACKUP);
                };
                if let Some(e) = guard(true) {
                    return Reply::err(&e);
                }
                b.set_folder(&folder)
            }
            "every" => {
                let Ok(days) = arg.trim().parse::<i32>() else {
                    return Reply::err(Self::USAGE_BACKUP);
                };
                if let Some(e) = guard(days > 0) {
                    return Reply::err(&e);
                }
                b.set_every_days(days)
            }
            "now" => {
                let Some(pw) = text("password") else {
                    return Reply::err(Self::USAGE_BACKUP);
                };
                if let Some(e) = guard(true) {
                    return Reply::err(&e);
                }
                b.back_up_now(&pw)
            }
            "cancel" => {
                b.cancel();
                return self.backup_reply(b);
            }
            "read" | "restore" => {
                let Ok(req) = serde_json::from_str::<RestoreRequest>(&json) else {
                    return Reply::err(Self::USAGE_BACKUP);
                };
                let password = Zeroizing::new(req.password);
                if let Some(e) = self.restore_error() {
                    return Reply::err(&e);
                }
                if sub == "read" {
                    return match b.read_info(&req.path, &password, &|| ct.is_cancelled()) {
                        Ok(info) => Reply::ok(CoreJson::to_string(&info).unwrap()),
                        Err(e) => self.backup_error(s, &sub, &e),
                    };
                }
                b.restore(&req.path, &password)
            }
            "undo" => {
                if let Some(e) = self.restore_error() {
                    return Reply::err(&e);
                }
                b.undo_restore(text("passphrase").as_deref().map(String::as_str))
            }
            "password-noted" | "rules-noted" | "recovery-noted" | "seen" => {
                if let Some(e) = locked {
                    return Reply::err(e);
                }
                match sub.as_str() {
                    "rules-noted" => b.rules_noted(),
                    "recovery-noted" => b.recovery_noted(),
                    "seen" => b.restore_seen(),
                    _ => b.password_noted(),
                }
            }
            "forget" => {
                if let Some(e) = locked {
                    return Reply::err(e);
                }
                if let Some(e) = self.restore_error() {
                    return Reply::err(&e);
                }
                b.forget_restore()
            }
            "restart" => {
                if !b.restart_wanted() {
                    return Reply::err("There is nothing to restart for.");
                }
                self.d.agent.restart();
                Ok(())
            }
            _ => return Reply::err(Self::USAGE_BACKUP),
        };
        match res {
            Ok(()) => {
                self.audit(s, &format!("backup {sub}"), 1, "");
                self.backup_reply(b)
            }
            Err(e) => self.backup_error(s, &sub, &e),
        }
    }

    fn backup_error(&self, s: &ClientSession, sub: &str, e: &BackupError) -> Reply {
        Log::warn_err(&format!("backup {sub}"), &e.to_string());
        self.audit(s, &format!("backup {sub}"), 0, "");
        Reply::err(&e.shown())
    }

    // PRIVACY: a restore puts another history in the place of this one, so it needs the identity check as soon as there is one here. A first start, or a PC without Hello and password that is unlocked, goes on without it.
    fn restore_error(&self) -> Option<String> {
        let empty = match (self.d.store)() {
            Some(st) => st.stats().is_ok_and(|s| s.rows == 0),
            None => self.d.home.as_ref().is_some_and(|h| !br_contracts::DataPaths::store_db(h).exists()),
        };
        if empty {
            return None;
        }
        if self.can_check_identity() {
            return self.identity_error(KEY);
        }
        self.lock_error(PipeKind::Ui).map(str::to_string)
    }

    fn backup_reply(&self, b: &BackupService) -> Reply {
        let mut st = b.status();
        st.can_check_identity = self.can_check_identity();
        if let Some(r) = &mut st.restore {
            r.no_password &= !self.password_is_set();
        }
        // PRIVACY: paths and results are part of the history; the locked window sees only that something runs.
        if self.is_locked(PipeKind::Ui) {
            st.folder.clear();
            st.failed = None;
            st.last = st.last.map(|l| BackupMade { path: String::new(), ..l });
        }
        Reply::ok(CoreJson::to_string(&st).unwrap())
    }
}
