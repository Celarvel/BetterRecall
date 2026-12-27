// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Settings > Backup: back up now, the folder, automatic backups with their password, and restore.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use br_contracts::backup::{
    BACKUP_DAYS, BACKUP_EXTENSION, BackupInfo, BackupPhase, BackupStatus, EARLIER_HISTORY_DAYS, RecoveryCode, RestorePhase, RestoreState,
    backup_password_ok,
};
use br_core::backup::restore::UNREADABLE;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, Render, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::agent_text::agent_text;
use crate::fluent::controls::{
    DialogHandler, FluentButton, FluentInfoBar, FluentProgressBar, FluentToggleButton, InfoBarSeverity, dialog_error,
    fluent_card, render_content_dialog_async, render_named_text_box, spoken,
};
use crate::fluent::icons::{COPY, glyph_icon};
use crate::fluent::page::{page_column, row_width};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::{tr, trf};
use crate::mock::types::format_date_time_g;
use crate::mock::{AgentApi, BackupCall, friendly_error_text};
use crate::views::presence::{DialogEpoch, PRESENCE_CANCEL_TEXT, PresenceCall, PresenceDone, PresencePrompt, escape_cancels};
use crate::views::settings_schema::format_decimal_size;

const PASSWORD_LETTERS: &[u8; 46] = b"abcdefghjkmnpqrtuvwxyACDEFGHJKMNPQRTUVWXY34679";
const PASSWORD_LENGTH: usize = 20;
const DIE: &str = "\u{2684}";
const SAMPLE_FOLDER: &str = r"D:\Backups";
const SAMPLE_FILE: &str = r"D:\Backups\BetterRecall 2026-12-20 190000.brarchive";

pub fn make_password() -> String {
    let mut out = String::new();
    let mut made = 0;
    while made < PASSWORD_LENGTH {
        let mut b = [0u8; 1];
        br_core::win32::fill_random(&mut b);
        let whole = 256 - 256 % PASSWORD_LETTERS.len();
        if usize::from(b[0]) >= whole {
            continue;
        }
        if made > 0 && made % 5 == 0 {
            out.push('-');
        }
        out.push(char::from(PASSWORD_LETTERS[usize::from(b[0]) % PASSWORD_LETTERS.len()]));
        made += 1;
    }
    out
}

type Found = Arc<Mutex<Option<(String, String, BackupInfo)>>>;

fn work(calls: Vec<BackupCall>) -> PresenceCall {
    Arc::new(move |a: &dyn AgentApi| calls.iter().try_for_each(|c| a.backup(c).map(drop)))
}

fn open_work(path: String, password: String, found: Found) -> PresenceCall {
    Arc::new(move |a: &dyn AgentApi| {
        let info = a.backup_read(&path, &password)?;
        *found.lock().unwrap_or_else(|e| e.into_inner()) = Some((path.clone(), password.clone(), info));
        Ok(())
    })
}

#[derive(Debug, PartialEq)]
enum After {
    Closed,
    Stays(Option<String>),
}

fn after(asking: bool, res: &Result<(), String>) -> After {
    match res {
        Err(e) if asking => After::Stays((e != tr(PRESENCE_CANCEL_TEXT)).then(|| agent_text(e))),
        _ => After::Closed,
    }
}

#[derive(Clone)]
enum Ask {
    BackUpNow,
    SetPassword,
    CheckPassword,
    RemovePassword,
    OpenBackup(String),
    Restore(String, Box<BackupInfo>),
    GoBack(bool),
    DeleteEarlier,
}

impl Ask {
    fn new_password(&self) -> bool {
        matches!(self, Self::BackUpNow | Self::SetPassword)
    }

    fn one_password(&self) -> bool {
        matches!(self, Self::CheckPassword | Self::OpenBackup(_) | Self::GoBack(true))
    }
}

pub struct BackupView {
    visit: DialogEpoch,
    agent: Arc<dyn AgentApi>,
    state: BackupStatus,
    loaded: bool,
    polling: bool,
    drawn: bool,
    busy: bool,
    presence: PresencePrompt,
    first: Entity<InputState>,
    second: Entity<InputState>,
    _subs: Vec<Subscription>,
    ask: Option<Ask>,
    ask_error: Option<String>,
    made: bool,
    copied: bool,
    opened_with: String,
    found: Found,
    banner: Option<(InfoBarSeverity, String)>,
}

fn when(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms).map(format_date_time_g).unwrap_or_default()
}

fn size(bytes: u64) -> String {
    format_decimal_size(i64::try_from(bytes).unwrap_or(i64::MAX))
}

fn reason(r: &RestoreState) -> Option<String> {
    let why = r.why.as_deref()?;
    Some(if why == UNREADABLE && !r.unread {
        tr("BetterRecall could not read its notes about a restore, so it started with the history that is complete.").to_string()
    } else {
        agent_text(why)
    })
}

fn setting_name(key: &str) -> String {
    match key {
        "inference.modelDir" => tr("Models folder").to_string(),
        "replay.exportDir" => tr("Folder for saved replays").to_string(),
        k => br_contracts::guarded_key_label(k).map_or(k, tr).to_string(),
    }
}

impl BackupView {
    pub fn new(agent: Arc<dyn AgentApi>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let presence = PresencePrompt::new(window, cx);
        let first = cx.new(|cx| InputState::new(window, cx).masked(true));
        let second = cx.new(|cx| InputState::new(window, cx).masked(true));
        let mut subs = vec![presence.subscribe_enter(|v: &mut Self| &mut v.presence, agent.clone(), Self::called, window, cx)];
        for input in [&first, &second] {
            subs.push(cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } if this.ask.is_some() => this.confirm(window, cx),
                InputEvent::Change => {
                    this.ask_error = None;
                    this.copied = false;
                    cx.notify();
                }
                _ => {}
            }));
        }
        let live = agent.is_live();
        let state = if live { BackupStatus::default() } else { agent.backup(&BackupCall::Status).unwrap_or_default() };
        Self {
            visit: DialogEpoch::default(),
            agent,
            state,
            loaded: !live,
            polling: false,
            drawn: false,
            busy: false,
            presence,
            first,
            second,
            _subs: subs,
            ask: None,
            ask_error: None,
            made: false,
            copied: false,
            opened_with: String::new(),
            found: Arc::default(),
            banner: None,
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.backup(&BackupCall::Status) }).await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(st) => {
                        this.state = st;
                        this.loaded = true;
                    }
                    Err(e) => {
                        this.loaded = false;
                        this.banner = Some((InfoBarSeverity::Error, friendly_error_text(e.kind, Some(&e.message))));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn poll_while_running(&mut self, cx: &mut Context<Self>) {
        if self.polling || !self.agent.is_live() {
            return;
        }
        self.polling = true;
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                let agent = weak.update(cx, |this, _| {
                    (this.state.running.is_some() && std::mem::take(&mut this.drawn)).then(|| this.agent.clone())
                });
                let Ok(Some(agent)) = agent else {
                    break;
                };
                let res = cx.background_spawn(async move { agent.backup(&BackupCall::Status) }).await;
                let _ = weak.update(cx, |this, cx| {
                    if let Ok(st) = res {
                        this.state = st;
                    }
                    cx.notify();
                });
            }
            let _ = weak.update(cx, |this, _| this.polling = false);
        })
        .detach();
    }

    fn call(&mut self, calls: Vec<BackupCall>, window: &mut Window, cx: &mut Context<Self>) {
        self.send(calls, Self::called, window, cx);
    }

    fn send(&mut self, calls: Vec<BackupCall>, done: PresenceDone<Self>, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        self.banner = None;
        cx.notify();
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            work(calls),
            done,
            window,
            cx,
        );
    }

    fn called(&mut self, res: Result<(), String>, _: &mut Window, cx: &mut Context<Self>) {
        self.busy = false;
        if let Err(e) = res {
            self.banner = Some((InfoBarSeverity::Error, agent_text(&e)));
        }
        self.reload(cx);
        cx.notify();
    }

    fn open(&mut self, ask: Ask, window: &mut Window, cx: &mut Context<Self>) {
        self.empty_inputs(window, cx);
        self.ask_error = None;
        if ask.new_password() || ask.one_password() {
            self.first.update(cx, |i, cx| i.focus(window, cx));
        }
        self.ask = Some(ask);
        self.keep_from_capture(window, true);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.empty_inputs(window, cx);
        self.ask = None;
        self.ask_error = None;
        self.opened_with.clear();
        self.keep_from_capture(window, false);
        cx.notify();
    }

    fn empty_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.made = false;
        self.copied = false;
        for input in [&self.first, &self.second] {
            input.update(cx, |i, cx| {
                i.set_value(String::new(), window, cx);
                i.set_masked(true, window, cx);
            });
        }
    }

    // PRIVACY: a made password is readable in the window; no recording, ours included, may hold it.
    fn keep_from_capture(&self, window: &Window, on: bool) {
        if self.agent.is_live()
            && let Some(hwnd) = crate::platform::hwnd_from_window(window)
        {
            crate::platform::window::hold_out_of_capture(hwnd, on);
        }
    }

    // PRIVACY: a dialog left open must not go on with a password after the window was locked or the page left.
    // PRIVACY: the agent names no folder and no failure while it is locked, so the page forgets them too.
    pub fn on_lock(&mut self, cx: &mut Context<Self>) {
        self.state.folder.clear();
        self.state.failed = None;
        self.state.last = None;
        self.banner = None;
        self.reload(cx);
    }

    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visit.close();
        if self.presence.is_waiting() {
            PresencePrompt::cancel(|v: &mut Self| &mut v.presence, Self::called, window, cx, self);
        }
        if self.ask.is_some() {
            self.close(window, cx);
        }
    }

    pub fn prompt_open(&self) -> bool {
        self.presence.is_open() || self.ask.is_some()
    }

    fn roll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = make_password();
        for input in [&self.first, &self.second] {
            input.update(cx, |i, cx| {
                i.set_value(password.clone(), window, cx);
                i.set_masked(false, window, cx);
            });
        }
        self.made = true;
        self.copied = false;
        self.ask_error = None;
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let password = self.first.read(cx).value().to_string();
        if password.is_empty() {
            return;
        }
        match crate::platform::clipboard::copy_secret(&password) {
            Ok(()) => self.copied = true,
            Err(_) => self.ask_error = Some(tr("The clipboard is in use. Try again.").to_string()),
        }
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = self.ask.clone() else {
            return;
        };
        let password = self.first.read(cx).value().to_string();
        if ask.new_password() {
            let problem = if !backup_password_ok(&password) {
                Some(tr("The password must have 8 characters or more."))
            } else if password != self.second.read(cx).value().as_ref() {
                Some(tr("The two passwords are not the same."))
            } else {
                None
            };
            if let Some(p) = problem {
                self.ask_error = Some(p.to_string());
                cx.notify();
                return;
            }
        }
        let calls = match ask {
            Ask::BackUpNow => vec![BackupCall::Now(password)],
            Ask::SetPassword => vec![BackupCall::SetPassword(password)],
            Ask::CheckPassword => return self.check(password, window, cx),
            Ask::RemovePassword => vec![BackupCall::RemovePassword],
            Ask::OpenBackup(path) => return self.read(path, password, window, cx),
            Ask::Restore(path, _) => vec![BackupCall::Restore { path, password: self.opened_with.clone() }],
            Ask::GoBack(_) => vec![BackupCall::Undo(password), BackupCall::Restart],
            Ask::DeleteEarlier => vec![BackupCall::Forget],
        };
        if self.busy {
            return;
        }
        self.ask_error = None;
        self.send(calls, Self::asked, window, cx);
    }

    // PRIVACY: the dialog stays until the answer is there, also behind the question who it is, so nothing typed is lost and no answer goes to the wrong place.
    fn asked(&mut self, res: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        match after(self.ask.is_some(), &res) {
            After::Closed => {
                self.close(window, cx);
                self.called(res, window, cx);
            }
            After::Stays(error) => self.stay(error, window, cx),
        }
    }

    fn stay(&mut self, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = false;
        self.ask_error = error;
        if self.ask.as_ref().is_some_and(|a| a.new_password() || a.one_password()) {
            self.first.update(cx, |i, cx| i.focus(window, cx));
        }
        cx.notify();
    }

    fn check(&mut self, password: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.ask_error = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.backup(&BackupCall::CheckPassword(password)) }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                if !matches!(this.ask, Some(Ask::CheckPassword)) {
                    return;
                }
                match res {
                    Ok(_) => {
                        this.close(window, cx);
                        this.banner = Some((InfoBarSeverity::Success, tr("The password is right.").to_string()));
                    }
                    Err(e) => this.ask_error = Some(agent_text(&e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn read(&mut self, path: String, password: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || password.is_empty() {
            return;
        }
        self.busy = true;
        self.ask_error = None;
        cx.notify();
        let work = open_work(path, password, self.found.clone());
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            work,
            Self::opened,
            window,
            cx,
        );
    }

    fn opened(&mut self, res: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.found.lock().unwrap_or_else(|e| e.into_inner()).take();
        if !matches!(self.ask, Some(Ask::OpenBackup(_))) {
            self.busy = false;
            cx.notify();
            return;
        }
        match (after(true, &res), found) {
            (After::Stays(error), _) => self.stay(error, window, cx),
            (After::Closed, Some((path, password, info))) => {
                self.busy = false;
                self.empty_inputs(window, cx);
                self.opened_with = password;
                self.ask = Some(Ask::Restore(path, Box::new(info)));
                cx.notify();
            }
            (After::Closed, None) => self.stay(None, window, cx),
        }
    }

    fn pick(&mut self, file: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            let sample = PathBuf::from(if file { SAMPLE_FILE } else { SAMPLE_FOLDER });
            self.picked(file, sample, window, cx);
            return;
        }
        let Some(hold) = crate::platform::claim_file_dialog() else {
            return;
        };
        let visit = self.visit.ticket();
        let picked = cx.prompt_for_paths(PathPromptOptions { files: file, directories: !file, multiple: false, prompt: None });
        cx.spawn_in(window, async move |weak, cx| {
            let picked = picked.await;
            drop(hold);
            let Ok(Ok(Some(paths))) = picked else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                if visit.is_open() {
                    this.picked(file, path, window, cx);
                }
            });
        })
        .detach();
    }

    fn picked(&mut self, file: bool, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let text = path.to_string_lossy().into_owned();
        if !file {
            self.call(vec![BackupCall::Folder(text)], window, cx);
            return;
        }
        if self.state.restore.as_ref().is_some_and(|r| r.earlier_kept && !r.closed) {
            self.banner = Some((InfoBarSeverity::Error, tr("Go back to the earlier history or delete it first.").to_string()));
            cx.notify();
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(BACKUP_EXTENSION)) {
            self.open(Ask::OpenBackup(text), window, cx);
        } else {
            self.banner = Some((InfoBarSeverity::Error, tr("This is not a BetterRecall backup. Choose a file that ends in .brarchive.").to_string()));
            cx.notify();
        }
    }

    pub fn render_prompt(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.presence
            .render("backup-presence-dlg", "backup-presence-box", |v: &mut Self| &mut v.presence, self.agent.clone(), Self::called, t, window, cx)
            .or_else(|| self.ask.as_ref().map(|a| self.render_ask(a, t, window, cx)))
    }

    fn password_boxes(&self, ask: &Ask, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let twice = ask.new_password();
        let name = if matches!(ask, Ask::GoBack(_)) { "Passphrase" } else { "Password" };
        let empty = self.first.read(cx).value().is_empty();
        let label = |text: &'static str| caption(tr(text)).text_color(t.text_primary);
        let boxed = |id: &'static str, name: &'static str, input: &Entity<InputState>| {
            render_named_text_box(id, tr(name), input, false, true, None, window, cx).flex_1().min_w_0()
        };
        v_flex()
            .gap(px(8.0))
            .child(label(name))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(4.0))
                    .child(boxed("backup-pw-1", name, &self.first))
                    .when(twice, |d| {
                        d.child(
                            FluentButton::new("backup-pw-make")
                                .accessible_name(tr("Make a password"))
                                .content(div().font_family("Segoe UI Symbol").text_size(px(18.0)).line_height(px(20.0)).child(DIE))
                                .size(px(36.0), px(32.0))
                                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                .on_click(cx.listener(|this, _, window, cx| this.roll(window, cx))),
                        )
                        .child(
                            FluentButton::new("backup-pw-copy")
                                .accessible_name(tr("Copy password"))
                                .content(glyph_icon(COPY, 16.0))
                                .size(px(36.0), px(32.0))
                                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                .disabled(empty)
                                .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                        )
                    }),
            )
            .when(twice, |d| d.child(label("Password again")).child(h_flex().w_full().child(boxed("backup-pw-2", "Password again", &self.second))))
            .when(self.made, |d| {
                d.child(caption(tr("Save this password somewhere else. Without it the backup cannot be opened.")).text_color(t.system_caution))
            })
            .when(self.copied, |d| {
                d.child(caption(tr("Copied. The clipboard is cleared after one minute.")).text_color(t.text_secondary))
            })
            .into_any_element()
    }

    fn render_ask(&self, ask: &Ask, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let mut lines: Vec<String> = Vec::new();
        let mut say = |s: &str| lines.push(s.to_string());
        let listed = matches!(ask, Ask::Restore(..)).then_some(2);
        let (title, primary, danger) = match ask {
            Ask::BackUpNow => {
                say(tr("This password is only for this backup. BetterRecall does not keep it."));
                say(tr("Without the password nobody can open a backup, not even us."));
                (tr("Back up now"), tr("Back up"), false)
            }
            Ask::SetPassword => {
                say(tr("All automatic backups from now on use this password. BetterRecall does not show it again."));
                say(tr("Without the password nobody can open a backup, not even us."));
                if self.state.password_set_ms.is_some() {
                    say(tr("Older backups still need the old password."));
                }
                (tr("Password for automatic backups"), tr("Save"), false)
            }
            Ask::CheckPassword => (tr("Check password"), tr("Check"), false),
            Ask::RemovePassword => {
                say(tr("Automatic backup is switched off. Backups that you have still need this password."));
                (tr("Remove the password?"), tr("Remove"), true)
            }
            Ask::OpenBackup(path) => {
                say(path);
                (tr("Open the backup"), tr("Open"), false)
            }
            Ask::Restore(_, i) => {
                say(&trf("Backup of {0}, {1}, made with BetterRecall {2}", &[&when(i.created_ms), &size(i.bytes), &i.app_version]));
                match (i.oldest_ms, i.newest_ms) {
                    (Some(a), Some(b)) => say(&trf("{0} screens from {1} to {2}", &[&i.captures, &when(a), &when(b)])),
                    _ => say(tr("This backup has no screens.")),
                }
                say(&trf("This replaces the history, settings and Recall Gate rules on this PC. What is here now is kept for {0} days, so you can go back.", &[&EARLIER_HISTORY_DAYS]));
                say(tr("Restored rules and automatic backup are off afterwards."));
                match i.recovery {
                    RecoveryCode::Same => {}
                    RecoveryCode::Other => say(tr("After the restore only the recovery code of the backup works, not the one of this PC.")),
                    RecoveryCode::Gone => say(tr("This backup has no recovery code, so no recovery code works after the restore. Create a new one then.")),
                }
                if i.password_was_asked {
                    say(tr("The backup asked for a password to unlock BetterRecall. It is not taken over and this PC has none, so set one in Security."));
                } else if i.no_password {
                    say(tr("This PC has no unlock password. The one from the backup is not taken over."));
                }
                if i.passphrase_off {
                    say(tr("BetterRecall will no longer ask for a passphrase at start. Turn it on again in Security after the restore."));
                }
                if i.stricter_filter {
                    say(tr("The NSFW filter on this PC is stricter than in the backup. Screens from the backup stay anyway. New screens follow the setting on this PC."));
                }
                let day = 24 * 60 * 60 * 1000i64;
                if i.oldest_ms.is_some_and(|o| chrono::Utc::now().timestamp_millis() - o > i64::from(i.retention_days) * day) {
                    say(&trf("Screens older than {0} days are deleted about a day after the restore.", &[&i.retention_days]));
                }
                if i.months_left_out > 0 {
                    say(tr("Some images were damaged when the backup was made and are not in it."));
                }
                say(tr("BetterRecall restarts by itself when the backup is ready. Leave the settings as they are until then."));
                (tr("Restore this backup?"), tr("Restore"), true)
            }
            Ask::GoBack(passphrase) => {
                say(tr("The history from before the restore comes back. Screens saved since the restore are deleted. BetterRecall restarts."));
                if *passphrase {
                    say(tr("That history has its own passphrase, the one from before the restore. Enter it here."));
                }
                (tr("Go back to the earlier history?"), tr("Go back"), true)
            }
            Ask::DeleteEarlier => {
                say(tr("The history from before the restore is deleted. This cannot be undone."));
                (tr("Delete the earlier history?"), tr("Delete"), true)
            }
        };
        let with_password = ask.new_password() || ask.one_password();
        let body_el = v_flex()
            .min_w(px(320.0))
            .gap(px(8.0))
            .children(lines.into_iter().enumerate().map(|(n, l)| {
                let line = spoken(("backup-dlg-line", n), l.clone(), body(l)).text_color(t.text_primary);
                if listed.is_none_or(|from| n < from) {
                    return line.into_any_element();
                }
                h_flex().w_full().items_start().gap(px(8.0)).child(body("•").text_color(t.text_secondary)).child(line.flex_1().min_w_0()).into_any_element()
            }))
            .when(with_password, |d| d.child(self.password_boxes(ask, t, window, cx)))
            .when(self.busy, |d| d.child(caption(tr("Checking…")).text_color(t.text_secondary)))
            .when_some(self.ask_error.clone(), |d, e| d.child(dialog_error(e, t)))
            .into_any_element();
        let close: DialogHandler = Rc::new(cx.listener(|this, _: &ClickEvent, window, cx| this.close(window, cx)));
        let close_click = close.clone();
        let dialog = render_content_dialog_async(
            "backup-dlg",
            title,
            body_el,
            primary,
            tr("Cancel"),
            danger,
            self.busy,
            t,
            cx.listener(|this, _, window, cx| this.confirm(window, cx)),
            move |ev: &ClickEvent, window: &mut Window, cx: &mut App| close_click(ev, window, cx),
        );
        escape_cancels(dialog, close)
    }

    fn row(&self, title: &str, lines: Vec<String>, buttons: Vec<AnyElement>, t: &FluentTheme) -> AnyElement {
        fluent_card(t)
            .py(px(12.0))
            .px(px(16.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(220.0))
                            .gap(px(2.0))
                            .child(body(title.to_string()).text_color(t.text_primary))
                            .children(lines.into_iter().map(|l| caption(l).text_color(t.text_secondary))),
                    )
                    .child(h_flex().flex_wrap().gap(px(8.0)).children(buttons)),
            )
            .into_any_element()
    }

    fn ask_button(&self, id: &'static str, label: &str, enabled: bool, ask: Ask, cx: &mut Context<Self>) -> AnyElement {
        FluentButton::new(id)
            .label(label.to_string())
            .disabled(!enabled || !self.loaded || self.busy)
            .on_click(cx.listener(move |this, _, window, cx| this.open(ask.clone(), window, cx)))
            .into_any_element()
    }

    fn render_restored(&self, r: &RestoreState, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let button = |id: &'static str, label: &str, calls: Vec<BackupCall>, cx: &mut Context<Self>| {
            FluentButton::new(id)
                .label(label.to_string())
                .disabled(self.busy)
                .on_click(cx.listener(move |this, _, window, cx| this.call(calls.clone(), window, cx)))
                .into_any_element()
        };
        let mut lines = Vec::new();
        let (title, buttons) = match r.phase {
            RestorePhase::Ready | RestorePhase::Swapping | RestorePhase::Undo | RestorePhase::Undoing => (
                tr("Restart BetterRecall to finish").to_string(),
                vec![button("backup-restart", tr("Restart now"), vec![BackupCall::Restart], cx)],
            ),
            RestorePhase::Restored => {
                lines.extend(reason(r));
                if r.no_password {
                    lines.push(tr("This PC has no unlock password. The one from the backup was not taken over. Set one in Security.").to_string());
                }
                if r.rules_off {
                    lines.push(tr("Restored rules are off until you review them. Turn on each one in Recall Gate.").to_string());
                }
                match r.recovery {
                    RecoveryCode::Same => {}
                    RecoveryCode::Other => lines.push(tr("The recovery code from before the restore no longer works, only the one of the backup does. Create a new one if you do not have it.").to_string()),
                    RecoveryCode::Gone => lines.push(tr("The recovery code from before the restore no longer works, and the backup had none. Create a new one.").to_string()),
                }
                if r.passphrase_off {
                    lines.push(tr("BetterRecall no longer asks for a passphrase at start. Turn it on again in Security.").to_string());
                }
                if self.state.every_days == 0 {
                    lines.push(tr("Automatic backup is off.").to_string());
                }
                lines.push(tr("If you use AI or integrations, enter their keys again.").to_string());
                if !r.not_taken.is_empty() {
                    let names: Vec<String> = r.not_taken.iter().map(|k| setting_name(k)).collect();
                    lines.push(trf("These stay as they were on this PC: {0}", &[&names.join(", ")]));
                }
                let mut buttons = Vec::new();
                if r.earlier_kept {
                    let until = r.restored_ms.unwrap_or_default() + EARLIER_HISTORY_DAYS * 24 * 60 * 60 * 1000;
                    lines.push(trf("The earlier history is kept until {0}.", &[&when(until)]));
                    buttons.push(self.ask_button("backup-go-back", tr("Go back"), true, Ask::GoBack(r.earlier_passphrase), cx));
                    buttons.push(self.ask_button("backup-drop-earlier", tr("Delete the earlier history"), true, Ask::DeleteEarlier, cx));
                } else {
                    buttons.push(button("backup-restored-ok", tr("OK"), vec![BackupCall::Seen, BackupCall::PasswordNoted, BackupCall::RulesNoted, BackupCall::RecoveryNoted, BackupCall::Forget], cx));
                }
                let title = if r.captures == 0 { tr("A backup was restored").to_string() } else { trf("Restored: backup of {0}, {1} screens", &[&when(r.backup_ms), &r.captures]) };
                (title, buttons)
            }
            RestorePhase::Failed => {
                lines.push(reason(r).unwrap_or_else(|| tr("The restored history did not open, so your history is as it was before.").to_string()));
                (tr("The backup was not restored").to_string(), vec![button("backup-failed-ok", tr("OK"), vec![BackupCall::Seen, BackupCall::Forget], cx)])
            }
        };
        Some(self.row(&title, lines, buttons, t))
    }
}

impl Render for BackupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drawn = true;
        let t = FluentTheme::of(cx);
        let st = self.state.clone();
        if st.running.is_some() {
            self.poll_while_running(cx);
        }
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let bar_w = row_width(crate::views::settings::settings_page_width(viewport_w));
        let mut cards: Vec<AnyElement> = Vec::new();

        if let Some((sev, msg)) = self.banner.clone() {
            cards.push(
                FluentInfoBar::new("backup-result", sev, "", msg)
                    .available_width(bar_w)
                    .on_close(cx.listener(|this, _, _, cx| {
                        this.banner = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        if let Some(text) = &st.restore_failed {
            cards.push(
                FluentInfoBar::new("backup-restore-failed", InfoBarSeverity::Error, tr("The backup was not restored"), agent_text(text))
                    .available_width(bar_w)
                    .closable(false)
                    .into_any_element(),
            );
        }
        if let Some(f) = &st.failed {
            cards.push(
                FluentInfoBar::new(
                    "backup-failed",
                    InfoBarSeverity::Warning,
                    trf("The backup of {0} was not made", &[&when(f.at_ms)]),
                    agent_text(&f.text),
                )
                .available_width(bar_w)
                .closable(false)
                .into_any_element(),
            );
        }
        if let Some(r) = st.restore.as_ref().filter(|r| !r.closed) {
            cards.extend(self.render_restored(r, &t, cx));
        }

        let folder_set = !st.folder.is_empty();
        let free = st.running.is_none();
        if let Some(r) = &st.running {
            let title = match r.phase {
                BackupPhase::Writing => tr("Writing the backup…"),
                BackupPhase::Checking => tr("Checking the backup…"),
                BackupPhase::Restoring => tr("Reading the backup…"),
            };
            let part = if r.total > 0 { r.done as f32 / r.total as f32 } else { 0.0 };
            cards.push(
                fluent_card(&t)
                    .py(px(12.0))
                    .px(px(16.0))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(8.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .child(div().flex_1().child(body(title).text_color(t.text_primary)))
                                    .child(
                                        FluentButton::new("backup-cancel")
                                            .label(tr("Cancel"))
                                            .on_click(cx.listener(|this, _, window, cx| this.call(vec![BackupCall::Cancel], window, cx))),
                                    ),
                            )
                            .child(FluentProgressBar::new("backup-progress", part).indeterminate(r.total == 0)),
                    )
                    .into_any_element(),
            );
        } else {
            let last = match &st.last {
                Some(l) => trf("Last backup: {0}, {1}", &[&when(l.at_ms), &size(l.bytes)]),
                None => tr("No backup yet.").to_string(),
            };
            let mut lines = vec![
                tr("One encrypted file with the history, its images, the settings and the rules. It is about as large as the history.").to_string(),
                last,
            ];
            if st.last.as_ref().is_some_and(|l| l.months_left_out > 0) {
                lines.push(tr("Some images are damaged and are not in the last backup.").to_string());
            }
            let now = self.ask_button("backup-now", tr("Back up now"), folder_set, Ask::BackUpNow, cx);
            cards.push(self.row(tr("Back up now"), lines, vec![now], &t));
        }

        let mut lines = vec![if folder_set { st.folder.clone() } else { tr("Choose a folder first. Another drive is best.").to_string() }];
        if st.folder_network {
            lines.push(tr("This folder is on the network. The encrypted file leaves this PC.").to_string());
        }
        if st.folder_synced {
            lines.push(tr("This folder seems to be synced to a cloud. The encrypted file is uploaded there.").to_string());
        }
        let browse = FluentButton::new("backup-browse")
            .label(tr("Browse"))
            .accessible_name(tr("Choose the backup folder"))
            .disabled(!self.loaded || self.busy)
            .on_click(cx.listener(|this, _, window, cx| this.pick(false, window, cx)))
            .into_any_element();
        cards.push(self.row(tr("Backup folder"), lines, vec![browse], &t));

        let has_password = st.password_set_ms.is_some();
        let choices = BACKUP_DAYS
            .iter()
            .map(|&d| {
                let label = match d {
                    0 => tr("Off").to_string(),
                    1 => tr("Once a day").to_string(),
                    d => trf("Every {0} days", &[&d]),
                };
                FluentToggleButton::new(("backup-every", d as usize), st.every_days == d)
                    .label(label)
                    .disabled(!self.loaded || self.busy || (d > 0 && !(folder_set && has_password)))
                    .on_toggle({
                        let weak = cx.entity().downgrade();
                        move |_, window, cx| {
                            let _ = weak.update(cx, |this, cx| this.call(vec![BackupCall::Every(d)], window, cx));
                        }
                    })
                    .into_any_element()
            })
            .collect();
        let mut lines = vec![tr("The newest 3 automatic backups stay, older ones are deleted. Backups made by hand are never deleted.").to_string()];
        if !(folder_set && has_password) {
            lines.push(tr("Choose a folder and set a password first.").to_string());
        }
        cards.push(self.row(tr("Automatic backup"), lines, choices, &t));

        let line = match st.password_set_ms {
            Some(ms) => trf("Password set on {0}", &[&when(ms)]),
            None => tr("No password set.").to_string(),
        };
        let mut buttons = vec![self.ask_button(
            "backup-pw-set",
            if has_password { tr("Change") } else { tr("Set a password") },
            true,
            Ask::SetPassword,
            cx,
        )];
        if has_password {
            buttons.push(self.ask_button("backup-pw-check", tr("Check password"), true, Ask::CheckPassword, cx));
            buttons.push(self.ask_button("backup-pw-remove", tr("Remove"), true, Ask::RemovePassword, cx));
        }
        cards.push(self.row(tr("Password for automatic backups"), vec![line], buttons, &t));

        let choose = FluentButton::new("backup-restore")
            .label(tr("Choose a file"))
            .accessible_name(tr("Restore a backup"))
            .disabled(!self.loaded || self.busy || !free)
            .on_click(cx.listener(|this, _, window, cx| this.pick(true, window, cx)))
            .into_any_element();
        let lines = vec![trf("Replaces the history on this PC. The history of now is kept for {0} days.", &[&EARLIER_HISTORY_DAYS])];
        cards.push(self.row(tr("Restore a backup"), lines, vec![choose], &t));

        cards.push(
            v_flex()
                .gap(px(4.0))
                .px(px(4.0))
                .pt(px(8.0))
                .child(body_strong(tr("Good to know")).text_color(t.text_primary))
                .children(
                    [
                        tr("Anyone who has the file and its password can read the whole history."),
                        tr("Without the password nobody can open a backup, not even us."),
                        tr("Screens that you delete stay in older backups."),
                        tr("Delete everything does not delete backups. Delete those files yourself."),
                        tr("Keys for AI and integrations are not in a backup, and neither are replays saved in a folder of your own."),
                    ]
                    .map(|l| caption(l).text_color(t.text_secondary)),
                )
                .into_any_element(),
        );
        crate::fluent::controls::page_scroll("backup-scroll", div()
            .id("backup-scroll")
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(page_column().children(cards)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{MockAgent, MockOptions};
    use crate::views::presence::through_password;

    #[test]
    fn a_made_password_is_strong_and_easy_to_read() {
        let _why = br_testwhy::why!("F4 change 3: the die makes at least 100 bits from the system random numbers, without letters that look alike, and the backup accepts it");
        assert!((PASSWORD_LETTERS.len() as f64).log2() * PASSWORD_LENGTH as f64 > 100.0);
        let distinct: std::collections::HashSet<u8> = PASSWORD_LETTERS.iter().copied().collect();
        assert_eq!(distinct.len(), PASSWORD_LETTERS.len());
        assert!(!PASSWORD_LETTERS.iter().any(|c| b"0Oo1Iil5Ss2Zz8B".contains(c)));
        let (a, b) = (make_password(), make_password());
        assert_ne!(a, b);
        assert_eq!(a.len(), PASSWORD_LENGTH + 3);
        assert!(backup_password_ok(&a));
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            seen.extend(make_password().bytes());
        }
        assert_eq!(seen.len(), PASSWORD_LETTERS.len() + 1, "every letter can come");
    }

    #[test]
    fn the_restore_card_says_recording_waits_only_while_it_does() {
        let _why = br_testwhy::why!("E4 on the Optiplex (f26961cf): after Dismiss the card still said that nothing is recorded; that sentence goes with the unread mark");
        let agent = MockAgent::new(MockOptions { backup: Some("not-restored".to_string()), ..MockOptions::default() });
        let mut r = agent.backup(&BackupCall::Status).unwrap().restore.unwrap();
        assert_eq!(reason(&r), r.why.as_deref().map(agent_text), "another reason stays as it is");
        (r.why, r.unread) = (Some(UNREADABLE.to_string()), true);
        assert_eq!(reason(&r), Some(agent_text(UNREADABLE)));
        r.unread = false;
        let after = reason(&r).unwrap();
        assert!(!after.is_empty() && UNREADABLE.starts_with(&after) && !after.contains("Nothing is recorded"), "{after}");
    }

    #[test]
    fn every_action_goes_on_after_the_unlock_password_f4() {
        let _why = br_testwhy::why!("F4 gate on the Optiplex: right backup password, then the unlock password, and the dialog was back with nothing opened; a wrong backup password was written on the page behind the dialog");
        let agent = || MockAgent::new(MockOptions { password_unlock: true, backup: Some("restored".to_string()), ..MockOptions::default() });
        let same = |a: PresenceDone<BackupView>, b: PresenceDone<BackupView>| std::ptr::fn_addr_eq(a, b);
        let (asked, called): (PresenceDone<BackupView>, PresenceDone<BackupView>) = (BackupView::asked, BackupView::called);
        let restore = BackupCall::Restore { path: "x".to_string(), password: "password".to_string() };
        for (name, calls, done) in [
            ("back up now", vec![BackupCall::Now("password".to_string())], asked),
            ("set the password", vec![BackupCall::SetPassword("password".to_string())], asked),
            ("restore", vec![restore], asked),
            ("go back", vec![BackupCall::Undo("password".to_string()), BackupCall::Restart], asked),
            ("delete the earlier history", vec![BackupCall::Forget], asked),
            ("folder", vec![BackupCall::Folder(r"D:\Backups".to_string())], called),
            ("automatic on", vec![BackupCall::Every(3)], called),
        ] {
            let (told, res) = through_password(&agent(), work(calls), done);
            assert!(same(told, done), "{name}: the answer goes to the one who asked");
            assert_eq!(after(true, &res), After::Closed, "{name}");
        }
        let undo = work(vec![BackupCall::Undo("something else".to_string())]);
        let (told, res) = through_password(&agent(), undo, asked);
        assert!(same(told, asked) && matches!(after(true, &res), After::Stays(Some(_))), "a wrong passphrase is said in the dialog");

        let opened: PresenceDone<BackupView> = BackupView::opened;
        for (password, right) in [("password", true), ("something else", false)] {
            let found = Found::default();
            let (told, res) = through_password(&agent(), open_work("x".to_string(), password.to_string(), found.clone()), opened);
            assert!(same(told, opened));
            assert_eq!(found.lock().unwrap().is_some(), right);
            assert_eq!(matches!(after(true, &res), After::Closed), right);
        }
        assert_eq!(after(true, &Err(tr(PRESENCE_CANCEL_TEXT).to_string())), After::Stays(None), "Cancel leaves the dialog as it was");
        assert_eq!(after(false, &Err("x".to_string())), After::Closed);
    }
}
