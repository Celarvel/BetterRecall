// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The delete verb and its texts.

use super::*;

impl CommandProcessor {
    pub(super) fn new_purge_token(&self, s: &mut ClientSession, scope: Option<PurgeScope>) -> String {
        let now = self.monotonic_now();
        s.purge_tokens.retain(|_, v| v.expires > now);
        let mut bytes = [0u8; 16];
        win32::fill_random(&mut bytes);
        let token = hex_lower(&bytes);
        let span = scope.as_ref().and_then(|sc| {
            if sc.kind == "last"
                && let (Some(f), Some(t)) = (sc.from, sc.to)
            {
                Some(t.signed_duration_since(f))
            } else {
                None
            }
        });
        s.purge_tokens.insert(
            token.clone(),
            PurgeTicket {
                scope,
                expires: now + Duration::from_secs(30),
                span,
            },
        );
        token
    }

    pub(super) fn purge(
        &self,
        s: &mut ClientSession,
        args: &[&str],
        raw_rest: &str,
        ct: &CancelToken,
    ) -> Reply {
        let ui = s.kind == PipeKind::Ui;
        if !ui {
            if !self.settings().ipc.allow_control {
                return Reply::err(Self::ERR_CONTROL_OFF);
            }
            if !self.settings().ipc.allow_purge {
                return Reply::err(Self::ERR_PURGE_OFF);
            }
            if let Some(locked) = self.lock_error_for(s) {
                return Reply::err(locked);
            }
        }
        let usage = if ui {
            Self::USAGE_PURGE_UI
        } else {
            Self::USAGE_PURGE
        };
        if args.is_empty() {
            return Reply::err(usage);
        }
        let sub = args[0].to_ascii_lowercase();
        // PRIVACY: the preview of a purge says how many captures an app or a site has, so it needs the approval to read.
        if sub != "confirm"
            && let Some(no) = self.read_refused(s, "purge preview", ct)
        {
            return no;
        }
        if ui
            && sub != "all"
            && sub != "confirm"
            && let Some(locked) = self.lock_error_for(s)
        {
            return Reply::err(locked);
        }

        let scope = match sub.as_str() {
            "confirm" => {
                if args.len() != 2 {
                    return Reply::err(usage);
                }
                let Some(ticket) = s.purge_tokens.remove(args[1]) else {
                    return Reply::err(Self::ERR_TOKEN);
                };
                if ticket.expires <= self.monotonic_now() {
                    return Reply::err(Self::ERR_TOKEN);
                }
                if ui
                    && ticket.scope.is_some()
                    && let Some(locked) = self.lock_error_for(s)
                {
                    return Reply::err(locked);
                }
                let Some(sc) = ticket.scope else {
                    let all = (self.d.purge_all)(ct);
                    if let Some(ref chat) = self.chat {
                        chat.clear();
                    }
                    let undeleted = self
                        .d
                        .purge_all_undeleted
                        .as_ref()
                        .map(|f| f())
                        .filter(|&v| v > 0);
                    return Reply::ok(
                        CoreJson::to_string(&PurgeResult {
                            purged: all,
                            undeleted,
                        })
                        .unwrap(),
                    );
                };
                let Some(st) = (self.d.store)() else {
                    return Reply::err(self.not_open_error());
                };
                let scope2 = match ticket.span {
                    Some(span) => PurgeScope::last(span),
                    None => sc,
                };
                let audit_queries = if scope2.kind == "app" || scope2.kind == "site" {
                    Some(audit_queries_for(&st, &scope2))
                } else {
                    None
                };
                // PRIVACY: hashes and open chats are cleared also when a step of the purge failed; the reply says so afterwards.
                let (mut n, mut undeleted, mut failed) = (None, None, Self::ERR_INTERNAL.to_string());
                match st.purge(&scope2) {
                    Ok(rows) => n = Some(rows),
                    Err(StoreError::ImagesLeft { rows, images, unreadable, reason }) => {
                        Log::warn_err("purge: images left on disk", &reason);
                        n = Some(rows);
                        undeleted = Some((images, unreadable));
                    }
                    Err(e @ StoreError::PurgePending) => failed = e.to_string(),
                    Err(e) => Log::warn_err("purge", &e.to_string()),
                }
                if let Some(queries) = audit_queries
                    && !queries.is_empty()
                {
                    let mut hashes: Vec<String> = Vec::new();
                    let mut seen = HashSet::new();
                    for q in queries {
                        for h in [self.query_hash(&q), Self::sha256_hex(&q)] {
                            if !h.is_empty() && seen.insert(h.clone()) {
                                hashes.push(h);
                            }
                        }
                    }
                    if let Err(e) = st.clear_audit_query_hashes(&hashes) {
                        Log::warn_err("purge: audit hashes", &e.to_string());
                        n = None;
                    }
                }
                if let Some(ref chat) = self.chat {
                    let window = scope2.kind == "last" || scope2.kind == "range";
                    chat.forget_captures(
                        |id| st.get(id).ok().flatten().is_none(),
                        if window { scope2.from } else { None },
                        if window { scope2.to } else { None },
                    );
                }
                if let Some((images, unreadable)) = undeleted {
                    self.d.agent.notify_privacy(
                        "Some images are not deleted yet",
                        &Self::images_left_text(images, unreadable),
                    );
                }
                let Some(n) = n else {
                    return Reply::err(&failed);
                };
                self.audit(s, "purge", n as i32, "");
                self.tell_replays_kept(&scope2, n);
                return Reply::ok(
                    CoreJson::to_string(&PurgeResult {
                        purged: n as i32,
                        undeleted: undeleted.map(|(images, unreadable)| images as i32 + i32::from(unreadable)),
                    })
                    .unwrap(),
                );
            }
            "all" if ui => {
                if self.d.keys.wrong_account() {
                    return Reply::err(Self::ERR_WRONG_ACCOUNT);
                }
                let pw = self.d.password.as_deref();
                let recent_unlock = self.recent(&self.last_unlock);
                let recent_nh = self.recent(&self.last_no_hello_purge);
                let recent_nh_pw = self.recent(&self.last_no_hello_purge_pw);

                let locked_wipe = self.hello_missing() && recent_nh;
                if args.len() == 1 {
                    let pw_authed_nh = self.hello_missing() && recent_nh_pw;
                    if !recent_unlock && !pw_authed_nh {
                        if locked_wipe {
                            return Reply::err(Self::ERR_PURGE_CONFIRM_DELETE);
                        }
                        return Reply::err(Self::ERR_UNLOCK_REQUIRED);
                    }
                } else if args.len() == 2 && args[1] == "DELETE" {
                    let allowed_delete = recent_unlock || locked_wipe;
                    if !allowed_delete {
                        return Reply::err(Self::ERR_UNLOCK_REQUIRED);
                    }
                } else if args.len() >= 2 && args[1].eq_ignore_ascii_case("password") {
                    let Some(pw) = pw.filter(|p| p.is_set()) else {
                        return Reply::err(Self::ERR_NO_PASSWORD);
                    };
                    let after_all = split_verb(raw_rest).1;
                    let after_pw_kw = after_all
                        .char_indices()
                        .find(|(_, c)| c.is_whitespace())
                        .map(|(idx, c)| &after_all[idx + c.len_utf8()..])
                        .unwrap_or("");
                    match pw.verify(Some(after_pw_kw)) {
                        PasswordCheck::NotSet => return Reply::err(Self::ERR_NO_PASSWORD),
                        PasswordCheck::Throttled => {
                            return Reply::err(&Self::err_too_many(
                                pw.retry_after_seconds().max(1),
                            ));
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
                        PasswordCheck::Ok => {
                            self.set_stamp(&self.last_no_hello_purge_pw);
                        }
                    }
                } else {
                    return Reply::err(usage);
                }
                let confirm = self.new_purge_token(s, None);
                return Reply::ok(
                    CoreJson::to_string(&PurgeConfirmReply {
                        confirm,
                        rows: None,
                    })
                    .unwrap(),
                );
            }
            "last" => {
                if args.len() == 2
                    && !args[1].is_empty()
                    && args[1].bytes().all(|b| b.is_ascii_digit())
                    && args[1].parse::<i64>().is_err()
                {
                    return Reply::err("Invalid seconds.");
                }
                if args.len() != 2 || !args[1].bytes().all(|b| b.is_ascii_digit()) {
                    return Reply::err(usage);
                }
                let Ok(secs) = args[1].parse::<i64>() else {
                    return Reply::err(usage);
                };
                if !(1..=3650 * 86_400).contains(&secs) {
                    return Reply::err("Invalid seconds.");
                }
                PurgeScope::last(ChronoDuration::seconds(secs))
            }
            "range" => {
                if args.len() != 3 {
                    return Reply::err(usage);
                }
                let (Some(from), Some(to)) = (Self::try_iso(args[1]), Self::try_iso(args[2]))
                else {
                    return Reply::err(usage);
                };
                if from >= to {
                    return Reply::err("Invalid from.");
                }
                PurgeScope::range(from, to)
            }
            "app" => {
                if args.len() < 2 {
                    return Reply::err(usage);
                }
                let app_name = Self::purge_app_name(&args[1..].join(" "));
                if app_name.is_empty() {
                    return Reply::err(usage);
                }
                PurgeScope::for_app(app_name)
            }
            "site" => {
                if args.len() != 2 {
                    return Reply::err(usage);
                }
                let host = Self::purge_site_host(args[1]);
                if EncryptedStore::normalize_site(Some(&host)).is_empty() {
                    return Reply::err(usage);
                }
                PurgeScope::for_site(host)
            }
            "id" => {
                if args.len() != 2 || args[1].len() > 64 {
                    return Reply::err(usage);
                }
                PurgeScope::for_id(args[1])
            }
            _ => return Reply::err(usage),
        };

        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(rows) = store.count_purge(&scope) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        let confirm = self.new_purge_token(s, Some(scope));
        Reply::ok(
            CoreJson::to_string(&PurgeConfirmReply {
                confirm,
                rows: Some(rows as i32),
            })
            .unwrap(),
        )
    }

    pub const IMAGES_UNREADABLE: &str = "The captures are gone, but some of their images can still be in a file that BetterRecall cannot read. That file also belongs to other captures. BetterRecall deletes it when those are deleted.";

    pub fn images_left_text(images: usize, unreadable: bool) -> String {
        if unreadable && images == 0 {
            return Self::IMAGES_UNREADABLE.to_string();
        }
        let what = if images == 1 {
            "The captures are gone, but 1 of their images is".to_string()
        } else {
            format!("The captures are gone, but {images} of their images are")
        };
        let mut text = format!("{what} still on disk. BetterRecall tries again within the hour and at the next start.");
        if unreadable {
            text.push_str(" Others can still be in a file that BetterRecall cannot read; it is deleted together with the other captures it belongs to.");
        }
        text
    }

    pub fn replays_kept_text(from_that_time: Option<usize>, edition: Edition, build: u32) -> String {
        let one = from_that_time == Some(1);
        let kept = match from_that_time {
            Some(1) => "1 saved replay from that time was kept.".to_string(),
            Some(n) => format!("{n} saved replays from that time were kept."),
            None => "Saved replays were not changed.".to_string(),
        };
        let it = if one { "it" } else { "them" };
        let everything = "use Delete everything, which also deletes your history.";
        let how = match (edition, install_choice(build), from_that_time) {
            (Edition::Full, _, Some(_)) => format!("You can delete {it} on the Replays page."),
            (Edition::Full, _, None) => "If one shows what you deleted, delete it on the Replays page.".to_string(),
            (Edition::Lite, InstallChoice::Both, Some(_)) => {
                format!("To delete {it}, switch to the full BetterRecall and use its Replays page, or {everything}")
            }
            (Edition::Lite, InstallChoice::Both, None) => format!(
                "If one shows what you deleted, switch to the full BetterRecall and delete it on its Replays page, or {everything}"
            ),
            (Edition::Lite, _, Some(_)) => format!("To delete {it}, {everything}"),
            (Edition::Lite, _, None) => format!("If one shows what you deleted, {everything}"),
        };
        format!("{kept} {how}")
    }

    pub(super) fn tell_replays_kept(&self, scope: &PurgeScope, purged: usize) {
        let count = match (scope.kind.as_str(), scope.from, scope.to) {
            ("last" | "range", Some(from), Some(to)) => {
                let clips = self.d.agent.list_replays();
                match clips.iter().filter(|c| c.overlaps(from, to)).count() {
                    0 => return,
                    n => Some(n),
                }
            }
            ("app" | "site", ..) if purged > 0 && !self.d.agent.list_replays().is_empty() => None,
            _ => return,
        };
        let edition = Edition::parse(&self.settings().inference.edition);
        let text = Self::replays_kept_text(count, edition, win32::windows_build());
        self.d.agent.notify_privacy("Saved replays kept", &text);
    }
}
