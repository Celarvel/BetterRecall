// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! CoreHost entry point coordinating Settings, KeyVault, BlobCipher, EncryptedStore, and PipeManager (`CoreHost.cs`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::Duration;

use br_contracts::{BenchReport, CoreHostOptions, DataPaths, PurgeNotice, PurgeScope, full_path};
use chrono::{DateTime, Utc};

use crate::ai::{ApiKeyStore, CloudDescriber, DescribeRedactor, PassThroughRedactor};
use crate::backup::service::BackupService;
use crate::cancel::{CancelToken, ListenerGuard};
use crate::crypto::{BlobCipher, KeyVault, UnlockPassword};
use crate::gate_guard::GateGuard;
use crate::ipc::{CommandDeps, CommandProcessor, PipeManager, PipeNameFn};
use crate::log::Log;
use crate::settings_guard::SettingsGuard;
use crate::settings_store::SettingsStore;
use crate::store::{EncryptedStore, ExportJournal, StoreError};
use crate::traits::{AgentControl, QueryEmbedder, Thumbnailer};

pub type ClientsChangedHandler = Arc<dyn Fn(i32) + Send + Sync>;
pub type PurgedHandler = Arc<dyn Fn(&PurgeNotice) + Send + Sync>;

struct StoreSlot {
    store: Option<Arc<EncryptedStore>>,
    purged_listener_id: Option<u64>,
    purged_all_at: Option<DateTime<Utc>>,
}

struct PipesState {
    pipes: Option<Arc<PipeManager>>,
    stopping: bool,
    stop_cv: Arc<Condvar>,
}

pub struct CoreHost {
    options: CoreHostOptions,
    settings: Arc<SettingsStore>,
    vault: Arc<KeyVault>,
    blobs: Arc<BlobCipher>,
    backup: Arc<BackupService>,
    store_gate: Mutex<()>,
    store_slot: Mutex<StoreSlot>,
    purging_all: AtomicBool,
    last_purge_all_undeleted: AtomicI32,
    pipes_state: Mutex<PipesState>,
    processor: Mutex<Option<Arc<CommandProcessor>>>,
    thumbs: Mutex<Option<Arc<dyn Thumbnailer>>>,
    describe_redactor: Mutex<Option<Arc<dyn DescribeRedactor>>>,
    pipe_name_override: Mutex<Option<PipeNameFn>>,
    clients_changed: Mutex<Vec<ClientsChangedHandler>>,
    purged_listeners: Arc<Mutex<Vec<(u64, PurgedHandler)>>>,
    next_purged_id: std::sync::atomic::AtomicU64,
    shutdown_cts: crate::cancel::CancelSource,
    _settings_guard: ListenerGuard,
    _baseline_guard: ListenerGuard,
}

pub(crate) fn read_bench_report(blobs: &BlobCipher, home: &Path) -> Option<BenchReport> {
    let path = DataPaths::bench_report(home);
    if !path.exists() {
        return None;
    }
    let read = || {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut blobs.open_read(&path).map_err(|e| e.to_string())?, &mut buf)
            .map_err(|e| e.to_string())?;
        serde_json::from_slice(&buf).map_err(|e| e.to_string())
    };
    read().map_err(|e| Log::warn_err("bench report unreadable", &e)).ok()
}

impl CoreHost {
    pub fn create(options: CoreHostOptions) -> Arc<Self> {
        Self::create_with_hello_probe(options, true)
    }

    pub fn create_with_hello_probe(options: CoreHostOptions, probe_hello: bool) -> Arc<Self> {
        let home = full_path(&options.home).unwrap_or_else(|_| options.home.clone());
        let install_dir =
            full_path(&options.install_dir).unwrap_or_else(|_| options.install_dir.clone());
        let opts = CoreHostOptions {
            home: home.clone(),
            install_dir,
        };
        let _ = fs::create_dir_all(&opts.home);
        if !Log::initialized() {
            Log::init(DataPaths::logs_dir(&opts.home), "core");
        }
        ExportJournal::sweep_in_background(&opts.home);
        let settings = Arc::new(SettingsStore::load(&opts.home));
        let temps = crate::atomic_file::sweep_home(&opts.home);
        if temps > 0 {
            Log::info(&format!("{temps} leftover temp file(s) deleted"));
        }
        if let Err(e) =
            br_contracts::replay_folders::remember(&opts.home, &settings.current().replay.export_dir)
        {
            Log::warn_err("replay folder not remembered", &e.to_string());
        }
        if br_contracts::developer::dev_build() {
            let mut s = settings.current();
            if br_contracts::developer::apply_dev_build(&mut s) {
                match settings.replace(s) {
                    Ok(None) => Log::info("dev build: Developer Mode on, log level debug, own windows captured"),
                    Ok(Some(why)) => Log::warn(&format!("dev build settings not applied: {why}")),
                    Err(e) => Log::warn_err("dev build settings not saved", &format!("{:?}", e.kind())),
                }
            }
        }
        Log::set_level(Log::parse_level(Some(&settings.current().log.level)));

        let settings_for_vault = settings.clone();
        let vault = Arc::new(KeyVault::new(
            &opts.home,
            move || settings_for_vault.current(),
            None,
            probe_hello,
        ));
        let blobs = Arc::new(BlobCipher::from_vault(vault.clone()));

        let vault_for_cb = vault.clone();
        let last_protection = Mutex::new(settings.current().security.key_protection);
        let settings_guard = settings.on_changed_guarded(move |s| {
            Log::set_level(Log::parse_level(Some(&s.log.level)));
            // LOCK: the vault gate is held across TPM calls (load, health check), so a save only re-wraps when key protection changed, off the saving thread.
            {
                let mut last = last_protection.lock().unwrap_or_else(|e| e.into_inner());
                if *last == s.security.key_protection {
                    return;
                }
                *last = s.security.key_protection.clone();
            }
            let vault = vault_for_cb.clone();
            if thread::Builder::new()
                .name("BetterRecall.KeyRewrap".to_string())
                .spawn(move || vault.migrate_if_needed())
                .is_err()
            {
                vault_for_cb.migrate_if_needed();
            }
        });

        Arc::new_cyclic(|weak| Self {
            _baseline_guard: Self::track_baseline(&settings, weak.clone()),
            backup: {
                let host: Weak<Self> = weak.clone();
                let store = Arc::new(move || host.upgrade().and_then(|h| h.store()));
                BackupService::new(&opts.home, vault.clone(), settings.clone(), store)
            },
            options: opts,
            settings,
            vault,
            blobs,
            store_gate: Mutex::new(()),
            store_slot: Mutex::new(StoreSlot {
                store: None,
                purged_listener_id: None,
                purged_all_at: None,
            }),
            purging_all: AtomicBool::new(false),
            last_purge_all_undeleted: AtomicI32::new(0),
            pipes_state: Mutex::new(PipesState {
                pipes: None,
                stopping: false,
                stop_cv: Arc::new(Condvar::new()),
            }),
            processor: Mutex::new(None),
            thumbs: Mutex::new(None),
            describe_redactor: Mutex::new(None),
            pipe_name_override: Mutex::new(None),
            clients_changed: Mutex::new(Vec::new()),
            purged_listeners: Arc::new(Mutex::new(Vec::new())),
            next_purged_id: std::sync::atomic::AtomicU64::new(1),
            shutdown_cts: crate::cancel::CancelSource::new(),
            _settings_guard: settings_guard,
        })
    }

    fn track_baseline(settings: &SettingsStore, host: Weak<Self>) -> ListenerGuard {
        let last = Mutex::new(settings.current());
        settings.on_changed_guarded(move |next| {
            let old = std::mem::replace(
                &mut *last.lock().unwrap_or_else(|e| e.into_inner()),
                next.clone(),
            );
            if let Some(h) = host.upgrade() {
                if old.retention != next.retention || old.storage != next.storage || !h.settings.lost_limits().is_empty() {
                    h.settle_limits();
                }
                SettingsGuard::record_change(
                    &h.options.home,
                    &h.vault,
                    h.store().as_deref(),
                    &h.settings,
                    &old,
                    next,
                );
            }
        })
    }

    pub fn home(&self) -> &Path {
        &self.options.home
    }

    pub fn install_dir(&self) -> &Path {
        &self.options.install_dir
    }

    pub fn settings(&self) -> &Arc<SettingsStore> {
        &self.settings
    }

    pub fn keys(&self) -> &Arc<KeyVault> {
        &self.vault
    }

    pub fn backup(&self) -> &Arc<BackupService> {
        &self.backup
    }

    pub fn blobs(&self) -> &Arc<BlobCipher> {
        &self.blobs
    }

    pub fn load_bench_report(&self) -> Option<BenchReport> {
        self.vault.key_loaded().then(|| read_bench_report(&self.blobs, &self.options.home)).flatten()
    }

    pub fn store(&self) -> Option<Arc<EncryptedStore>> {
        self.store_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .clone()
    }

    pub fn purging_all(&self) -> bool {
        self.purging_all.load(Ordering::Acquire)
    }

    pub fn settle_limits(&self) -> bool {
        self.store()
            .is_some_and(|st| crate::retention_memory::settle(&self.settings, &st))
    }

    pub fn last_purge_all_undeleted(&self) -> i32 {
        self.last_purge_all_undeleted.load(Ordering::Acquire)
    }

    pub fn set_describe_redactor(&self, redactor: Option<Arc<dyn DescribeRedactor>>) {
        *self
            .describe_redactor
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = redactor;
    }

    pub fn describe_redactor(&self) -> Option<Arc<dyn DescribeRedactor>> {
        self.describe_redactor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_pipe_name_override(&self, name_for: Option<PipeNameFn>) {
        *self
            .pipe_name_override
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = name_for;
    }

    pub fn pipe_manager(&self) -> Option<Arc<PipeManager>> {
        self.pipes_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pipes
            .clone()
    }

    pub fn processor(&self) -> Option<Arc<CommandProcessor>> {
        self.processor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_export_running(&self) -> bool {
        self.processor()
            .is_some_and(|p| p.is_export_running())
    }

    pub fn is_work_running(&self) -> bool {
        self.processor().is_some_and(|p| p.is_work_running()) || self.purging_all() || self.backup.is_running()
    }

    pub fn is_work_held(&self) -> bool {
        self.processor().is_some_and(|p| p.is_work_held())
    }

    pub fn hold_work(&self, on: bool) {
        if let Some(p) = self.processor() {
            p.hold_work(on);
        }
    }

    pub fn enter_work(&self) -> Result<Option<crate::ipc::command_processor::WorkPass>, &'static str> {
        self.processor().map_or(Ok(None), |p| p.enter_work())
    }

    pub fn set_work_gate(&self, gate: Option<crate::ipc::command_processor::WorkGate>) {
        if let Some(p) = self.processor() {
            p.set_work_gate(gate);
        }
    }

    pub fn has_work_gate(&self) -> bool {
        self.processor().is_some_and(|p| p.has_work_gate())
    }

    pub fn on_clients_changed(&self, cb: impl Fn(i32) + Send + Sync + 'static) {
        self.clients_changed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(cb));
    }

    pub fn on_purged(&self, cb: impl Fn(&PurgeNotice) + Send + Sync + 'static) -> ListenerGuard {
        let id = self.next_purged_id.fetch_add(1, Ordering::Relaxed);
        self.purged_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, Arc::new(cb)));
        let list = self.purged_listeners.clone();
        ListenerGuard::new(move || {
            list.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(lid, _)| *lid != id);
        })
    }

    fn on_store_purged(&self, notice: &PurgeNotice) {
        if let Some(proc) = self
            .processor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            proc.on_store_purged(notice);
        }
        let handlers: Vec<PurgedHandler> = self
            .purged_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, h)| h.clone())
            .collect();
        for h in handlers {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(notice))).is_err() {
                Log::warn("purge listener failed");
            }
        }
    }

    fn wire_store(self: &Arc<Self>, store: Arc<EncryptedStore>) -> (Arc<EncryptedStore>, u64) {
        let weak = Arc::downgrade(self);
        let lid = store.on_purged(move |n| {
            if let Some(host) = weak.upgrade() {
                host.on_store_purged(n);
            }
        });
        let purged_all_at = self
            .store_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .purged_all_at;
        if let Some(at) = purged_all_at {
            let _ = store.fence_up_to(at);
        }
        (store, lid)
    }

    pub fn open_store(self: &Arc<Self>, ct: &CancelToken) -> Result<(), StoreError> {
        loop {
            if self.store().is_some() {
                return Ok(());
            }
            if ct.is_cancelled() {
                return Err(StoreError::Cancelled);
            }
            let loaded_silent = match self.vault.try_load_silent() {
                Ok(b) => b,
                Err(crate::crypto::CryptoError::KeyLost(msg)) => {
                    return Err(StoreError::KeyLost(msg));
                }
                Err(e) => return Err(StoreError::Crypto(e)),
            };
            if !loaded_silent {
                Log::info("data key needs the passphrase; waiting for unlock");
                while !self.vault.key_loaded() {
                    if ct.is_cancelled() {
                        return Err(StoreError::Cancelled);
                    }
                    if self.vault.wait_loaded(Duration::from_millis(100)) {
                        break;
                    }
                    if self.vault.key_loaded() || !self.vault.needs_passphrase() {
                        break;
                    }
                }
            }
            if self.open_loaded(ct)? {
                return Ok(());
            }
        }
    }

    pub fn open_store_if_loaded(self: &Arc<Self>, ct: &CancelToken) -> Result<bool, StoreError> {
        self.open_loaded(ct)
    }

    fn open_loaded(self: &Arc<Self>, ct: &CancelToken) -> Result<bool, StoreError> {
        if ct.is_cancelled() {
            return Err(StoreError::Cancelled);
        }
        let gate = self.store_gate.lock().unwrap_or_else(|e| e.into_inner());
        if self.store().is_some() {
            return Ok(true);
        }
        if !self.vault.key_loaded() {
            return Ok(false);
        }
        let opened = match EncryptedStore::open_with_vault(
            &self.options.home,
            self.vault.clone(),
            None,
        ) {
            Ok(s) => Arc::new(s),
            Err(StoreError::KeyLost(msg)) => return Err(StoreError::KeyLost(msg)),
            Err(e) if e.is_not_a_db() => {
                return Err(StoreError::KeyLost(
                    "The data key does not open this store.".to_string(),
                ));
            }
            Err(e) => return Err(e),
        };
        let (wired, lid) = self.wire_store(opened);
        {
            let mut slot = self.store_slot.lock().unwrap_or_else(|e| e.into_inner());
            slot.store = Some(wired);
            slot.purged_listener_id = Some(lid);
        }
        Log::info("store opened");
        drop(gate);
        self.vault.store_opened();
        self.settle_limits();
        Ok(true)
    }

    pub fn start_pipes(
        self: &Arc<Self>,
        agent: Arc<dyn AgentControl>,
        embedder: Arc<dyn QueryEmbedder>,
        thumbnailer: Arc<dyn Thumbnailer>,
    ) {
        {
            let st = self.pipes_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.pipes.is_some() {
                return;
            }
        }
        *self.thumbs.lock().unwrap_or_else(|e| e.into_inner()) = Some(thumbnailer.clone());

        let host_for_store = self.clone();
        let host_for_purge = self.clone();
        let host_for_undel = self.clone();
        let redactor = self
            .describe_redactor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| Arc::new(PassThroughRedactor));

        let processor = Arc::new(CommandProcessor::new(CommandDeps {
            settings: self.settings.clone(),
            store: Arc::new(move || host_for_store.store()),
            keys: self.vault.clone(),
            agent,
            embedder,
            thumbnailer,
            purge_all: Arc::new(move |ct| host_for_purge.purge_all(ct)),
            purge_all_undeleted: Some(Arc::new(move || host_for_undel.last_purge_all_undeleted())),
            blobs: Some(self.blobs.clone()),
            home: Some(self.options.home.clone()),
            password: Some(Arc::new(UnlockPassword::new(&self.options.home))),
            ai_key: Some(Arc::new(ApiKeyStore::new(&self.options.home))),
            describer: Some(Arc::new(CloudDescriber::new())),
            redactor: Some(redactor),
            chat_http: None,
            chat_providers: None,
        }));
        processor.set_backup(self.backup.clone());
        processor.attach();
        *self.processor.lock().unwrap_or_else(|e| e.into_inner()) = Some(processor.clone());

        let home_for_names = self.options.home.clone();
        let name_for = self
            .pipe_name_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| {
                Arc::new(move |kind, s| PipeManager::default_name_for_home(kind, s, &home_for_names))
            });

        let host_for_pm_store = self.clone();
        let pipes = Arc::new(PipeManager::new(
            self.settings.clone(),
            processor,
            &self.options.install_dir,
            Arc::new(move || host_for_pm_store.store()),
            Some(name_for),
        ));
        let host_for_clients = self.clone();
        pipes.on_clients_changed(move |n| {
            let handlers = host_for_clients
                .clients_changed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            for h in handlers {
                h(n);
            }
        });
        pipes.start();
        let mut st = self.pipes_state.lock().unwrap_or_else(|e| e.into_inner());
        st.pipes = Some(pipes);
    }

    pub fn stop_pipes(&self) {
        let to_stop = {
            let mut st = self.pipes_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.stopping {
                let cv = st.stop_cv.clone();
                while st.stopping {
                    st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                return;
            }
            let Some(p) = st.pipes.clone() else {
                return;
            };
            st.stopping = true;
            p
        };

        to_stop.stop();

        let mut st = self.pipes_state.lock().unwrap_or_else(|e| e.into_inner());
        st.pipes = None;
        st.stopping = false;
        st.stop_cv.notify_all();
    }

    pub fn purge_all(self: &Arc<Self>, _ct: &CancelToken) -> i32 {
        // PRIVACY: Delete everything also takes the key that signs a bypass, so nothing is left that could vouch for it.
        if let Err(e) = self.settings.end_bypass(&br_contracts::bypass::BypassFeature::ALL, None) {
            Log::warn_err("bypass: end not saved, tried again", &e);
        }

        // PRIVACY: a backup or restore that runs on would write the deleted history again.
        self.backup.stop(Duration::from_secs(3));
        let _aside = self.backup.hold_aside();
        let _gate = self.store_gate.lock().unwrap_or_else(|e| e.into_inner());
        self.purging_all.store(true, Ordering::Release);
        struct PurgingAll<'a>(&'a AtomicBool);
        impl Drop for PurgingAll<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let purging = PurgingAll(&self.purging_all);
        let (old_store, old_lid) = {
            let mut slot = self.store_slot.lock().unwrap_or_else(|e| e.into_inner());
            (slot.store.take(), slot.purged_listener_id.take())
        };
        let mut rows = 0i32;
        if let Some(ref st) = old_store
            && let Ok(n) = st.count_purge(&PurgeScope {
                kind: "all".to_string(),
                from: None,
                to: None,
                app: None,
                site: None,
                id: None,
            })
        {
            rows = n as i32;
        }

        if let Some(ref st) = old_store {
            if let Some(lid) = old_lid {
                st.remove_purged_listener(lid);
            }
            st.close_for_purge_all();
        }
        drop(old_store);

        let holds = DataPaths::holds_file(&self.options.home);
        if holds.exists()
            && let Err(e) = fs::remove_file(&holds)
        {
            Log::error_err("holds.json delete failed", &e.to_string());
        }

        let notice = PurgeNotice {
            reason: "all".to_string(),
            ids: Vec::new(),
            from: Some(DateTime::<Utc>::MIN_UTC),
            to: Some(Utc::now()),
            newest: None,
            scope: None,
        };
        self.on_store_purged(&notice);

        EncryptedStore::delete_files(&self.options.home);
        let taint = DataPaths::developer_mode_used_file(&self.options.home);
        if taint.exists()
            && let Err(e) = fs::remove_file(&taint)
        {
            Log::error_err("developer-mode-used delete failed", &e.to_string());
        }
        let _ = self.vault.destroy_key();
        let guard = DataPaths::settings_guard_file(&self.options.home);
        if guard.exists()
            && let Err(e) = fs::remove_file(&guard)
        {
            Log::error_err("settings-guard delete failed", &e.to_string());
        }
        let ended = DataPaths::bypass_ended_file(&self.options.home);
        if ended.exists()
            && let Err(e) = fs::remove_file(&ended)
        {
            Log::error_err("bypass-ended delete failed", &e.to_string());
        }
        GateGuard::delete_files(&self.options.home);

        let mut undeleted = 0i32;
        for attempt in 0..=20 {
            let last = attempt >= 20;
            let mut failed = 0i32;
            for p in self.replay_files() {
                if let Err(e) = fs::remove_file(&p) {
                    failed += 1;
                    if !last {
                        continue;
                    }
                    Log::error_err("replay delete failed", &e.to_string());
                    ExportJournal::add(Some(&self.options.home), &p);
                }
            }
            if failed == 0 || last {
                undeleted = failed;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        self.last_purge_all_undeleted
            .store(undeleted, Ordering::Release);
        if undeleted > 0 {
            Log::error(&format!(
                "purge all: {undeleted} replay file(s) could not be deleted (in use); deleted at the next start"
            ));
        } else if let Err(e) = br_contracts::replay_folders::forget_cleared(
            &self.options.home,
            &self.settings.current().replay.export_dir,
        ) {
            Log::warn_err("replay folder list not cleared", &e.to_string());
        }

        if let Some(thumbs) = self.thumbs.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            thumbs.clear_cache();
        }
        Log::info("purge all done");

        {
            let mut slot = self.store_slot.lock().unwrap_or_else(|e| e.into_inner());
            slot.purged_all_at = Some(Utc::now());
        }
        drop(purging);

        if self.vault.try_load_silent().unwrap_or(false) {
            if let Ok(new_store) =
                EncryptedStore::open_with_vault(&self.options.home, self.vault.clone(), None)
            {
                let (wired, lid) = self.wire_store(Arc::new(new_store));
                let mut slot = self.store_slot.lock().unwrap_or_else(|e| e.into_inner());
                slot.store = Some(wired);
                slot.purged_listener_id = Some(lid);
            }
        } else {
            let host_bg = self.clone();
            let ct = self.shutdown_cts.token();
            let _ = thread::Builder::new()
                .name("BetterRecall.ReopenAfterPurge".to_string())
                .spawn(move || {
                    let _ = host_bg.open_store(&ct);
                });
        }

        rows
    }

    fn replay_files(&self) -> Vec<PathBuf> {
        let files_in = |dir: &Path| -> Vec<PathBuf> {
            match fs::read_dir(dir) {
                Ok(entries) => entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect(),
                Err(_) => Vec::new(),
            }
        };
        let mut out = files_in(&DataPaths::replays_dir(&self.options.home));
        out.extend(br_contracts::replay_folders::clips(
            &self.options.home,
            &self.settings.current().replay.export_dir,
        ));
        out
    }

    pub fn shutdown(&self) {
        self.shutdown_cts.cancel();
        self.backup.stop(Duration::from_secs(3));
        self.stop_pipes();
        let mut slot = self.store_slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.store = None;
        slot.purged_listener_id = None;
    }
}

impl Drop for CoreHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}
