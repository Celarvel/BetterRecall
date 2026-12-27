// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Runs one backup or restore at a time, by hand or when the automatic one is due.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::backup::{
    BACKUP_DAYS, BACKUP_EXTENSION, BackupInfo, BackupMade, BackupPhase, BackupRunning, BackupStatus, RestorePhase,
    backup_password_ok,
};
use br_contracts::{AuditEntry, Settings};
use chrono::Utc;
use zeroize::Zeroizing;

use super::container::MasterKey;
use super::state::BackupState;
use super::target::{TargetIo, at_target};
use super::{BackupError, Job, Step, restore};
use crate::crypto::{KeyVault, UnlockPassword};
use crate::log::Log;
use crate::settings_store::SettingsStore;
use crate::store::EncryptedStore;
use crate::store::snapshot::WAL_LIMIT;
use crate::win32;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const STOPS_BEFORE_ALERT: i32 = 3;
const STUCK: Duration = Duration::from_millis(500);
const NO_ANSWER_AFTER: Duration = Duration::from_secs(10 * 60);
const MIN_BETWEEN_AUTOMATIC: Duration = Duration::from_secs(60 * 60);

type StoreFn = Arc<dyn Fn() -> Option<Arc<EncryptedStore>> + Send + Sync>;
type RulesOff = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Listener = Arc<dyn Fn(BackupEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupEvent {
    Done { automatic: bool },
    Failed { automatic: bool, first: bool, text: String },
    RestoreReady,
    Noted,
    RestoreFailed { text: String },
}

struct Work {
    running: Option<BackupRunning>,
    last_automatic: Option<Instant>,
    restore_failed: Option<String>,
    wrong: (i32, i64),
    ended_by: Option<BackupError>,
}

pub struct BackupService {
    home: PathBuf,
    keys: Arc<KeyVault>,
    settings: Arc<SettingsStore>,
    store: StoreFn,
    work: Mutex<Work>,
    state_gate: Mutex<()>,
    aside: Mutex<()>,
    next_deletes: Mutex<Option<Instant>>,
    cancel: AtomicBool,
    io: Arc<TargetIo>,
    network: AtomicBool,
    rules_off: Mutex<Option<RulesOff>>,
    listener: Mutex<Option<Listener>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Ended(Arc<BackupService>);

impl Drop for Ended {
    fn drop(&mut self) {
        locked(&self.0.work).running = None;
    }
}

impl BackupService {
    pub fn new(home: &Path, keys: Arc<KeyVault>, settings: Arc<SettingsStore>, store: StoreFn) -> Arc<Self> {
        Arc::new(Self {
            home: home.to_path_buf(),
            keys,
            settings,
            store,
            work: Mutex::new(Work { running: None, last_automatic: None, restore_failed: None, wrong: (0, 0), ended_by: None }),
            state_gate: Mutex::new(()),
            aside: Mutex::new(()),
            next_deletes: Mutex::new(None),
            cancel: AtomicBool::new(false),
            io: Arc::default(),
            network: AtomicBool::new(false),
            rules_off: Mutex::new(None),
            listener: Mutex::new(None),
        })
    }

    pub fn set_rules_off(&self, f: impl Fn(&str) -> Option<String> + Send + Sync + 'static) {
        *locked(&self.rules_off) = Some(Arc::new(f));
    }

    pub fn set_listener(&self, f: impl Fn(BackupEvent) + Send + Sync + 'static) {
        *locked(&self.listener) = Some(Arc::new(f));
    }

    fn tell(&self, e: BackupEvent) {
        let f = locked(&self.listener).clone();
        if let Some(f) = f {
            f(e);
        }
    }

    fn open_store(&self) -> Result<Arc<EncryptedStore>, BackupError> {
        (self.store)().ok_or(BackupError::Refused("The history is not open yet."))
    }

    fn change<T>(&self, f: impl FnOnce(&mut BackupState) -> Result<T, BackupError>) -> Result<T, BackupError> {
        let store = self.open_store()?;
        let _g = locked(&self.state_gate);
        let mut s = BackupState::load(&store)?;
        let out = f(&mut s)?;
        s.save(&store)?;
        self.note_network(&s);
        Ok(out)
    }

    pub fn status(&self) -> BackupStatus {
        let mut out = BackupStatus { restore: restore::state(&self.home), ..Default::default() };
        if let Some(s) = &mut out.restore {
            s.recovery = restore::recovery_to_tell(&self.home, s);
        }
        {
            let w = locked(&self.work);
            out.running = w.running.clone();
            out.restore_failed = w.restore_failed.clone();
        }
        if let Some(r) = &mut out.restore {
            r.before.clear();
        }
        if let Some(store) = (self.store)()
            && let Ok(s) = BackupState::load(&store)
        {
            out.password_set_ms = s.password_set_ms.filter(|_| s.password_set());
            out.password_wait_s = UnlockPassword::wait_seconds(s.locked_until_ms, Utc::now());
            out.folder_network = win32::on_network(Path::new(&s.folder));
            out.folder_synced = synced_folder(&s.folder);
            out.folder = s.folder;
            out.every_days = s.every_days;
            out.last = s.last;
            out.failed = s.failed;
        }
        out
    }

    pub fn is_running(&self) -> bool {
        locked(&self.work).running.is_some()
    }

    pub fn uses_network_folder(&self) -> bool {
        self.network.load(Ordering::Acquire)
    }

    pub fn look_at_folder(&self) {
        if let Some(store) = (self.store)()
            && let Ok(s) = BackupState::load(&store)
        {
            self.note_network(&s);
        }
    }

    fn note_network(&self, s: &BackupState) {
        self.network.store(s.every_days > 0 && win32::on_network(Path::new(&s.folder)), Ordering::Release);
    }

    pub fn set_password(&self, password: &str) -> Result<(), BackupError> {
        if !backup_password_ok(password) {
            return Err(BackupError::Refused("The password must have 8 characters or more."));
        }
        let master = MasterKey::new(password)?;
        self.change(|s| {
            s.set_master(Some(&master), Utc::now().timestamp_millis());
            Ok(())
        })?;
        Log::info("backup: password set");
        Ok(())
    }

    pub fn remove_password(&self) -> Result<(), BackupError> {
        self.cancel_automatic();
        self.change(|s| {
            s.set_master(None, 0);
            Ok(())
        })?;
        Log::info("backup: password removed, automatic backup off");
        Ok(())
    }

    // PRIVACY: the same waiting time as for the unlock password, kept in the store, so a restart does not reset it.
    pub fn check_password(&self, password: &str) -> Result<bool, BackupError> {
        let store = self.open_store()?;
        let _g = locked(&self.state_gate);
        let mut s = BackupState::load(&store)?;
        let master = s.master().ok_or(BackupError::Refused("No backup password is set."))?;
        let now = Utc::now();
        UnlockPassword::cap_lockout(&mut s.locked_until_ms, now);
        let wait = UnlockPassword::wait_seconds(s.locked_until_ms, now);
        if wait > 0 {
            return Err(BackupError::Wait(wait));
        }
        let right = master.opens_with(password)?;
        s.wrong_tries = if right { 0 } else { s.wrong_tries + 1 };
        s.locked_until_ms = if right { 0 } else { UnlockPassword::lockout_until(s.wrong_tries, now) };
        s.save(&store)?;
        Ok(right)
    }

    pub fn set_folder(&self, folder: &str) -> Result<(), BackupError> {
        let path = Path::new(folder.trim());
        if !path.is_absolute() || !path.is_dir() {
            return Err(BackupError::FolderMissing);
        }
        let full = br_contracts::layout::full_path(path)?;
        let own = br_contracts::layout::full_path(&self.home)?;
        let lower = |p: &Path| p.to_string_lossy().to_lowercase().trim_end_matches('\\').to_string();
        if format!("{}\\", lower(&full)).starts_with(&format!("{}\\", lower(&own))) {
            return Err(BackupError::Refused("Choose a folder outside the BetterRecall data folder."));
        }
        self.change(|s| {
            s.set_folder(&full.to_string_lossy());
            Ok(())
        })
    }

    pub fn set_every_days(&self, days: i32) -> Result<(), BackupError> {
        if !BACKUP_DAYS.contains(&days) {
            return Err(BackupError::Refused("Unknown interval."));
        }
        if days == 0 {
            self.cancel_automatic();
        }
        self.change(|s| {
            if days > 0 && !s.password_set() {
                return Err(BackupError::Refused("Set a password for automatic backups first."));
            }
            if days > 0 && s.folder.is_empty() {
                return Err(BackupError::Refused("Choose a backup folder first."));
            }
            s.every_days = days;
            s.try_after_ms = 0;
            Ok(())
        })
    }

    fn begin(self: &Arc<Self>, phase: BackupPhase, automatic: bool) -> Result<Ended, BackupError> {
        let mut w = locked(&self.work);
        if w.running.is_some() {
            return Err(BackupError::Refused("A backup or restore is running."));
        }
        w.running = Some(BackupRunning { phase, done: 0, total: 0, automatic });
        w.restore_failed = None;
        w.ended_by = None;
        self.cancel.store(false, Ordering::Release);
        Ok(Ended(self.clone()))
    }

    fn progress(&self, phase: BackupPhase, done: u64, total: u64) {
        if let Some(r) = &mut locked(&self.work).running {
            (r.phase, r.done, r.total) = (phase, done, total);
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        self.io.cancel();
    }

    pub fn cancel_automatic(&self) {
        if locked(&self.work).running.as_ref().is_some_and(|r| r.automatic) {
            self.cancel();
        }
    }

    fn end_because(&self, why: BackupError) {
        locked(&self.work).ended_by.get_or_insert(why);
        self.cancel();
    }

    // LOCK: runs on the timer thread, never on the backup thread, which may be the one that hangs.
    pub fn watch(&self) {
        if locked(&self.work).running.is_none() {
            return;
        }
        if self.io.waiting().is_some_and(|d| d >= NO_ANSWER_AFTER) {
            self.end_because(BackupError::NoAnswer);
        } else if self.cancel.load(Ordering::Acquire) && self.io.waiting().is_some_and(|d| d >= STUCK) {
            self.io.cancel();
        }
        if let Some(store) = (self.store)()
            && store.end_snapshot_over_limit(WAL_LIMIT)
        {
            Log::warn("backup: ended, because the log of the history grew too large meanwhile");
            self.end_because(BackupError::TooSlow);
        }
    }

    // LOCK: at quit the thread is given time to delete its unfinished file; what is left is deleted at the next start through the export journal.
    pub fn stop(&self, wait: Duration) {
        self.cancel();
        let until = Instant::now() + wait;
        while locked(&self.work).running.is_some() && Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
            if self.io.waiting().is_some_and(|d| d >= STUCK) {
                self.io.cancel();
            }
        }
    }

    pub fn back_up_now(self: &Arc<Self>, password: &str) -> Result<(), BackupError> {
        if !backup_password_ok(password) {
            return Err(BackupError::Refused("The password must have 8 characters or more."));
        }
        let store = self.open_store()?;
        let s = BackupState::load(&store)?;
        if s.folder.is_empty() {
            return Err(BackupError::Refused("Choose a backup folder first."));
        }
        let ended = self.begin(BackupPhase::Writing, false)?;
        let (me, password) = (self.clone(), Zeroizing::new(password.to_string()));
        spawn("BetterRecall.Backup", move || {
            let _ended = ended;
            let res = MasterKey::new(&password).and_then(|m| me.make(&store, &m, &s.folder, false));
            drop(password);
            me.settle(&store, res, false);
        })
    }

    pub fn run_if_due(self: &Arc<Self>) -> bool {
        let Some(store) = (self.store)() else {
            return false;
        };
        if locked(&self.work).last_automatic.is_some_and(|t| t.elapsed() < MIN_BETWEEN_AUTOMATIC) {
            return false;
        }
        let Ok(mut s) = BackupState::load(&store) else {
            return false;
        };
        self.note_network(&s);
        if !s.due(Utc::now().timestamp_millis()) {
            return false;
        }
        let Some(master) = s.master() else {
            return false;
        };
        let Ok(ended) = self.begin(BackupPhase::Writing, true) else {
            return false;
        };
        locked(&self.work).last_automatic = Some(Instant::now());
        let me = self.clone();
        spawn("BetterRecall.Backup", move || {
            let _ended = ended;
            let res = me.make(&store, &master, &s.folder, true);
            me.settle(&store, res, true);
        })
        .is_ok()
    }

    fn make(&self, store: &EncryptedStore, master: &MasterKey, folder: &str, automatic: bool) -> Result<(BackupMade, MasterKey), BackupError> {
        let _quiet = win32::BackgroundThread::begin();
        let _io = self.io.enter();
        let now = Utc::now();
        let settings = self.settings.current();
        let started = Instant::now();
        let made = super::create(
            &Job {
                home: &self.home,
                store,
                keys: &self.keys,
                settings: &settings,
                master,
                folder: Path::new(folder),
                automatic,
                app_version: APP_VERSION,
                now,
            },
            &|| self.cancel.load(Ordering::Acquire),
            &mut |step, done, total| {
                let phase = if step == Step::Writing { BackupPhase::Writing } else { BackupPhase::Checking };
                self.progress(phase, done, total);
            },
        )?;
        Log::info(&format!("backup: {} MB written and checked in {} s", made.bytes >> 20, started.elapsed().as_secs()));
        Ok((
            BackupMade {
                at_ms: now.timestamp_millis(),
                path: made.path.to_string_lossy().into_owned(),
                bytes: made.bytes,
                automatic,
                months_left_out: made.months_left_out,
            },
            MasterKey { salt: master.salt, kdf: master.kdf, key: master.key.clone() },
        ))
    }

    fn settle(&self, store: &EncryptedStore, res: Result<(BackupMade, MasterKey), BackupError>, automatic: bool) {
        let res = res.map_err(|e| locked(&self.work).ended_by.take().unwrap_or(e));
        let made_one = res.is_ok();
        let _g = locked(&self.state_gate);
        let verb = if automatic { "backup automatic" } else { "backup" };
        audit(store, verb, i32::from(res.is_ok()));
        let mut s = match BackupState::load(store) {
            Ok(s) => s,
            Err(e) => {
                Log::warn_err("backup: the result was not saved", &e.to_string());
                return;
            }
        };
        let event = match res {
            Ok((made, master)) => {
                s.succeeded(made, &master);
                BackupEvent::Done { automatic }
            }
            Err(e) => {
                Log::warn_err("backup: not made", &e.to_string());
                let mut e = e;
                let mut stopped = matches!(e, BackupError::Cancelled | BackupError::HistoryChanged | BackupError::Busy);
                let first = !s.failed.as_ref().is_some_and(|f| f.automatic);
                if stopped && automatic {
                    s.stopped += 1;
                    if s.stopped >= STOPS_BEFORE_ALERT {
                        (stopped, e) = (false, BackupError::StoppedOften);
                    }
                }
                if stopped {
                    s.try_after_ms = Utc::now().timestamp_millis() + 10 * 60 * 1000;
                    if automatic {
                        locked(&self.work).last_automatic = None;
                    }
                } else {
                    s.failed(Utc::now().timestamp_millis(), e.shown(), automatic);
                }
                BackupEvent::Failed { automatic, first: first && !stopped, text: e.shown() }
            }
        };
        if let Err(e) = s.save(store) {
            Log::warn_err("backup: the result was not saved", &e.to_string());
        }
        drop(_g);
        self.tell(event);
        if made_one && automatic {
            // LOCK: the folder may not answer, so nothing is locked while old files are deleted there.
            let _io = self.io.enter();
            let gone = s.delete_old();
            if !gone.is_empty()
                && let Err(e) = self.change(|s| {
                    s.forget_deleted(&gone);
                    Ok(())
                })
            {
                Log::warn_err("backup: the list of automatic backups was not saved", &e.to_string());
            }
        }
    }

    fn counted<T>(&self, f: impl FnOnce() -> Result<T, BackupError>) -> Result<T, BackupError> {
        let now = Utc::now();
        let wait = UnlockPassword::wait_seconds(locked(&self.work).wrong.1, now);
        if wait > 0 {
            return Err(BackupError::Wait(wait));
        }
        let res = f();
        let mut w = locked(&self.work);
        match &res {
            Err(BackupError::WrongPassword) => {
                w.wrong.0 += 1;
                w.wrong.1 = UnlockPassword::lockout_until(w.wrong.0, now);
            }
            Ok(_) => w.wrong = (0, 0),
            Err(_) => {}
        }
        res
    }

    pub fn read_info(&self, path: &str, password: &str, stop: &dyn Fn() -> bool) -> Result<BackupInfo, BackupError> {
        let path = archive_path(path)?;
        let present = self.settings.current();
        self.counted(|| restore::read_info(&self.home, &path, password, &present, stop))
    }

    pub fn restore(self: &Arc<Self>, path: &str, password: &str) -> Result<(), BackupError> {
        let path = archive_path(path)?;
        let rules_off = locked(&self.rules_off).clone().ok_or(BackupError::Refused("Not ready yet. Try again."))?;
        let ended = self.begin(BackupPhase::Restoring, false)?;
        let (me, password) = (self.clone(), Zeroizing::new(password.to_string()));
        spawn("BetterRecall.Restore", move || {
            let _ended = ended;
            let _io = me.io.enter();
            let before = restore::fingerprint(&me.home);
            let present: Settings = me.settings.current();
            let res = me.counted(|| {
                restore::build(
                    &restore::Request {
                        home: &me.home,
                        path: &path,
                        password: &password,
                        present: &present,
                        before: before.clone(),
                        rules_off: &*rules_off,
                        prepare: None,
                    },
                    &|| me.cancel.load(Ordering::Acquire),
                    &mut |done, total| me.progress(BackupPhase::Restoring, done, total),
                )
            });
            if let Some(store) = (me.store)() {
                audit(&store, "backup restore prepared", i32::from(res.is_ok()));
            }
            match res {
                Ok(_) => me.tell(BackupEvent::RestoreReady),
                Err(e) => {
                    Log::warn_err("restore: not done", &e.to_string());
                    if !matches!(e, BackupError::Cancelled) {
                        locked(&me.work).restore_failed = Some(e.shown());
                    }
                    me.tell(BackupEvent::RestoreFailed { text: e.shown() });
                }
            }
        })
    }

    // LOCK: held by everything that deletes the earlier history, goes back to it or changes the state of a restore, and by Delete everything, which takes it before the store gate. The listener is called without it.
    pub fn hold_aside(&self) -> MutexGuard<'_, ()> {
        locked(&self.aside)
    }

    pub fn undo_restore(&self, passphrase: Option<&str>) -> Result<(), BackupError> {
        self.undo_restore_with(passphrase, None)
    }

    pub fn undo_restore_with(&self, passphrase: Option<&str>, prepare: Option<&dyn Fn(&KeyVault)>) -> Result<(), BackupError> {
        let _g = self.hold_aside();
        restore::ask_undo(&self.home, &self.settings.current(), passphrase, prepare)
    }

    pub fn forget_restore(&self) -> Result<(), BackupError> {
        if locked(&self.work).running.as_ref().is_some_and(|r| r.phase == BackupPhase::Restoring) {
            return Err(BackupError::Refused("A backup or restore is running."));
        }
        let _g = self.hold_aside();
        Ok(restore::close(&self.home)?)
    }

    pub fn password_noted(&self) -> Result<(), BackupError> {
        self.noted(restore::password_noted)
    }

    pub fn rules_noted(&self) -> Result<(), BackupError> {
        self.noted(restore::rules_noted)
    }

    pub fn recovery_noted(&self) -> Result<(), BackupError> {
        self.noted(restore::recovery_noted)
    }

    pub fn restore_seen(&self) -> Result<(), BackupError> {
        self.noted(restore::seen)
    }

    fn noted(&self, change: fn(&Path) -> std::io::Result<()>) -> Result<(), BackupError> {
        {
            let _g = self.hold_aside();
            change(&self.home)?;
        }
        self.tell(BackupEvent::Noted);
        Ok(())
    }

    pub fn delete_expired_restore(&self) {
        let Ok(_g) = self.aside.try_lock() else {
            return;
        };
        if let Err(e) = restore::expire(&self.home, (self.store)().is_some()) {
            Log::warn_err("restore: the earlier history could not be deleted", &e.to_string());
        }
        let now = Instant::now();
        let mut next = locked(&self.next_deletes);
        if next.is_some_and(|t| now < t) {
            return;
        }
        if let Err(e) = restore::delete_in_earlier(&self.home, None) {
            *next = Some(now + Duration::from_secs(600));
            Log::warn_err("restore: deletes wait for the earlier history", &e.to_string());
        }
    }

    pub fn automatic_failed(&self) -> Option<Option<String>> {
        let store = (self.store)()?;
        let s = BackupState::load(&store).ok()?;
        Some(s.failed.filter(|f| f.automatic).map(|f| f.text))
    }

    pub fn restart_wanted(&self) -> bool {
        matches!(restore::state(&self.home), Some(s) if matches!(s.phase, RestorePhase::Ready | RestorePhase::Undo))
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), BackupError> {
    thread::Builder::new().name(name.to_string()).spawn(f).map(drop).map_err(BackupError::Io)
}

fn archive_path(path: &str) -> Result<PathBuf, BackupError> {
    let p = PathBuf::from(path.trim());
    let named = p.extension().is_some_and(|e| e.eq_ignore_ascii_case(BACKUP_EXTENSION));
    if !p.is_absolute() || !named || !at_target(|| p.is_file()) {
        return Err(BackupError::Refused("The backup file was not found."));
    }
    Ok(p)
}

fn audit(store: &EncryptedStore, verb: &str, ok: i32) {
    if let Err(e) = store.append_audit(&AuditEntry {
        ts: Utc::now(),
        pipe: "agent".to_string(),
        client_pid: std::process::id() as i32,
        client_image: "BetterRecall".to_string(),
        verb: verb.to_string(),
        result_count: ok,
        query_sha256: String::new(),
    }) {
        Log::warn_err("backup: audit entry", &e.to_string());
    }
}

pub fn synced_folder(folder: &str) -> bool {
    let known = ["OneDrive", "OneDriveCommercial", "OneDriveConsumer"];
    let path = folder.to_lowercase();
    if path.is_empty() {
        return false;
    }
    let inside = known.iter().filter_map(std::env::var_os).any(|d| {
        let d = d.to_string_lossy().to_lowercase();
        !d.is_empty() && path.starts_with(d.trim_end_matches('\\'))
    });
    inside
        || Path::new(&path).components().any(|c| {
            let c = c.as_os_str().to_string_lossy();
            ["onedrive", "dropbox", "google drive", "googledrive", "my drive", "iclouddrive", "nextcloud", "pcloud"]
                .iter()
                .any(|n| c.starts_with(n))
        })
}
