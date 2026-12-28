// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Top-level install, uninstall, and modify orchestration.

use std::cmp::Ordering;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use br_contracts::replay_folders::{self, out_of_reach};
use br_contracts::{DataPaths, Edition, InstallLayout, PipeNames, Settings, atomic_file, full_path, strip_jsonc};
use br_fetch::{
    Catalog, ComponentState, FetchError, FetchProgress, InstallOptions, ModelSet,
    install_components, remove_components_from_catalog,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Profile};
use windows::core::PCWSTR;

use crate::InstallError;
use crate::ctx::{Ctx, known_folder, to_wide_nul};
use crate::edition::{installed_edition, model_set_for};
use crate::extract::{
    StagingGuard, available_disk_space, extract_to_staging_with_progress_and_spaces, read_install_marker,
    sweep_stale_staging,
};
use crate::log::log_line;
use crate::payload::{
    read_setup_manifest, read_trailer, stub_len, unsigned_stub_header_fixups,
};
use crate::progress::{NoProgress, Progress, Step};
use crate::registry;
use crate::running::{
    Closed, agent_running, close_running_report, normalized_dir_prefix, path_is_under_prefix,
};
use crate::shims;
use crate::shortcut;
use crate::swap::{old_folder_path, old_folders, remove_with_retry, rename_with_retry, restore_interrupted_swap, swap_into_place, sweep_old_folders};
use crate::tpm::KeyDelete;

pub const SETUP_EXE: &str = "BetterRecall-Setup.exe";

pub const SETUP_MUTEX: &str = PipeNames::SETUP_MUTEX;
pub const SETUP_LOCK: &str = PipeNames::SETUP_LOCK;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelMode {
    Full,
    Minimal,
    #[default]
    Later,
}

impl ModelMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Minimal => "minimal",
            Self::Later => "later",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "minimal" => Some(Self::Minimal),
            "later" => Some(Self::Later),
            _ => None,
        }
    }

    pub fn to_model_set(self) -> Option<ModelSet> {
        match self {
            Self::Full => Some(ModelSet::Full),
            Self::Minimal => Some(ModelSet::Minimal),
            Self::Later => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelsResult {
    Complete,
    Skipped,
    Cancelled,
    Offline,
    LoadsLater,
    Failed(String),
}

#[derive(Debug, Clone, Default)]
pub struct InstallOpts {
    pub allow_downgrade: bool,
    pub model_mode: ModelMode,
    pub skip_model_download: bool,
    pub edition: Option<Edition>,
    pub catalog: Option<Catalog>,
    pub trust_root: Option<br_integrity::TrustRoot>,
}

#[derive(Debug, Clone, Default)]
pub struct ModifyOpts {
    pub model_mode: ModelMode,
    pub catalog: Option<Catalog>,
    pub trust_root: Option<br_integrity::TrustRoot>,
}

#[derive(Debug, Clone, Default)]
pub struct UninstallOpts {
    pub delete_data: bool,
    pub keep_models: bool,
    pub trust_root: Option<br_integrity::TrustRoot>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataLeft {
    pub files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
    pub exports: Vec<PathBuf>,
    pub tpm_key: bool,
}

impl DataLeft {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.folders.is_empty() && !self.tpm_key
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Installed {
        version: String,
        models: ModelsResult,
    },
    Modified {
        mode: ModelMode,
        models: ModelsResult,
    },
    Uninstalled {
        reboot_required: bool,
        data_folder_kept: Option<PathBuf>,
        models_kept: Option<PathBuf>,
        data_kept: Option<PathBuf>,
        data_left: DataLeft,
    },
    NothingToDo,
    Relaunched,
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestHookEvent {
    AcquireSetupMutex,
    ReleaseSetupMutex,
    CloseRunning,
    StartAgent,
    StartUi,
    DownloadModels,
    StageModels,
    ModelsLockedAtStart,
    DeleteTpmKey,
}

struct TestHookState {
    events: Vec<TestHookEvent>,
    stub_start_agent: bool,
    ui_was_open: bool,
    tpm_delete: KeyDelete,
}

thread_local! {
    static TEST_HOOKS: std::cell::RefCell<Option<TestHookState>> =
        const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub struct TestHookGuard {
    _private: (),
}

impl TestHookGuard {
    #[doc(hidden)]
    pub fn install(stub_start_agent: bool) -> Self {
        TEST_HOOKS.with(|cell| {
            *cell.borrow_mut() = Some(TestHookState {
                events: Vec::new(),
                stub_start_agent,
                ui_was_open: false,
                tpm_delete: KeyDelete::NoKey,
            });
        });
        Self { _private: () }
    }

    #[doc(hidden)]
    pub fn pretend_ui_was_open(&self) {
        TEST_HOOKS.with(|cell| {
            if let Some(s) = cell.borrow_mut().as_mut() {
                s.ui_was_open = true;
            }
        });
    }

    #[doc(hidden)]
    pub fn pretend_tpm_delete(&self, result: KeyDelete) {
        TEST_HOOKS.with(|cell| {
            if let Some(s) = cell.borrow_mut().as_mut() {
                s.tpm_delete = result;
            }
        });
    }

    #[doc(hidden)]
    pub fn events(&self) -> Vec<TestHookEvent> {
        TEST_HOOKS.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|s| s.events.clone())
                .unwrap_or_default()
        })
    }
}

impl Drop for TestHookGuard {
    fn drop(&mut self) {
        TEST_HOOKS.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

fn record_hook(event: TestHookEvent) {
    TEST_HOOKS.with(|cell| {
        if let Some(state) = cell.borrow_mut().as_mut() {
            state.events.push(event);
        }
    });
}

fn is_start_agent_stubbed() -> bool {
    TEST_HOOKS.with(|cell| cell.borrow().as_ref().is_some_and(|s| s.stub_start_agent))
}

fn close_running_hooked(ctx: &Ctx) -> Result<bool, InstallError> {
    close_running_hooked_report(ctx).map(|c| c.agent)
}

fn close_running_hooked_report(ctx: &Ctx) -> Result<Closed, InstallError> {
    record_hook(TestHookEvent::CloseRunning);
    let mut closed = close_running_report(ctx)?;
    closed.ui_visible |= TEST_HOOKS.with(|cell| cell.borrow().as_ref().is_some_and(|s| s.ui_was_open));
    Ok(closed)
}

fn free_model_files(
    ctx: &Ctx,
    progress: &dyn Progress,
    early: &std::cell::Cell<Option<bool>>,
) -> bool {
    if !ctx.start_after {
        return false;
    }
    progress.step(Step::Closing);
    let closed = acquire_setup_mutex(&ctx.home).and_then(|_mutex| close_running_hooked_report(ctx));
    match closed {
        Ok(c) => {
            if !c.agent && !c.ui_visible {
                return false;
            }
            early.set(Some(c.ui_visible));
            true
        }
        Err(e) => {
            log_line(&ctx.home, &format!("could not close BetterRecall to replace a model file: {e}"));
            false
        }
    }
}

pub fn resolve_models_dir(home: &Path) -> PathBuf {
    read_custom_models_dir(home)
        .unwrap_or_else(|| DataPaths::models_dir(home, &Settings::default()))
}

pub(crate) fn remaining_model_bytes(
    models_dir: &Path,
    cat: &Catalog,
    set: ModelSet,
    planned: &br_fetch::Selection,
) -> u64 {
    let states = br_fetch::installed_state(models_dir, cat);
    cat.components_for(set)
        .into_iter()
        .map(|c| {
            let state = states
                .iter()
                .find(|(id, _)| id == &c.id)
                .map(|(_, st)| *st)
                .unwrap_or(ComponentState::Missing);
            match state {
                ComponentState::Missing => planned.filter(&[c]).first().map_or(0, |f| f.bytes),
                ComponentState::Complete => br_fetch::remaining_bytes_with(models_dir, c, planned, false),
                ComponentState::Partial => br_fetch::remaining_bytes_with(models_dir, c, planned, true),
            }
        })
        .fold(0u64, u64::saturating_add)
}

pub fn installed_full_only_components<'a>(
    models_dir: &Path,
    catalog: &'a Catalog,
) -> Vec<&'a br_fetch::Component> {
    catalog
        .components_for(ModelSet::Full)
        .into_iter()
        .filter(|c| !c.sets.iter().any(|s| s == ModelSet::Minimal.as_str()))
        .filter(|c| models_dir.join(&c.id).join("manifest.json").is_file())
        .collect()
}

pub fn present_full_only_components<'a>(
    models_dir: &Path,
    catalog: &'a Catalog,
) -> Vec<&'a br_fetch::Component> {
    catalog
        .components_for(ModelSet::Full)
        .into_iter()
        .filter(|c| !c.sets.iter().any(|s| s == ModelSet::Minimal.as_str()))
        .filter(|c| models_dir.join(&c.id).exists())
        .collect()
}

pub fn detect_existing_model_mode(ctx: &Ctx, catalog: Option<&Catalog>) -> Option<ModelMode> {
    if let Some(stored) = registry::read_model_mode(ctx) {
        return Some(stored);
    }
    let owned_cat;
    let cat = match catalog {
        Some(c) => Some(c),
        None => {
            owned_cat = Catalog::embedded().ok();
            owned_cat.as_ref()
        }
    };
    if let Some(c) = cat {
        let models_dir = resolve_models_dir(&ctx.home);
        let full_only = c
            .components_for(ModelSet::Full)
            .into_iter()
            .filter(|comp| !comp.sets.iter().any(|s| s == ModelSet::Minimal.as_str()))
            .count();
        if full_only > 0 && installed_full_only_components(&models_dir, c).len() == full_only {
            return Some(ModelMode::Full);
        }
    }
    None
}

pub fn preselected_model_mode(ctx: &Ctx, catalog: Option<&Catalog>) -> Option<ModelMode> {
    let known = detect_existing_model_mode(ctx, catalog);
    if matches!(known, Some(ModelMode::Full | ModelMode::Later)) {
        return known;
    }
    let owned_cat;
    let cat = match catalog {
        Some(c) => Some(c),
        None => {
            owned_cat = Catalog::embedded().ok();
            owned_cat.as_ref()
        }
    };
    if cat.is_some_and(|c| full_models_but_speech_installed(&resolve_models_dir(&ctx.home), c)) {
        return Some(ModelMode::Full);
    }
    known
}

fn full_models_but_speech_installed(models_dir: &Path, catalog: &Catalog) -> bool {
    let mut needed = catalog
        .components_for(ModelSet::Full)
        .into_iter()
        .filter(|c| !c.sets.iter().any(|s| s == ModelSet::Minimal.as_str()))
        .filter(|c| !br_contracts::whisper_models::is_speech_component(&c.id))
        .peekable();
    needed.peek().is_some() && needed.all(|c| models_dir.join(&c.id).join("manifest.json").is_file())
}

pub fn full_only_to_remove_on_modify<'a>(
    prev_mode: Option<ModelMode>,
    models_dir: &Path,
    catalog: &'a Catalog,
) -> Vec<&'a br_fetch::Component> {
    match prev_mode {
        Some(ModelMode::Minimal | ModelMode::Later) => Vec::new(),
        Some(ModelMode::Full) | None => present_full_only_components(models_dir, catalog),
    }
}

pub fn effective_model_mode(ctx: &Ctx, catalog: Option<&Catalog>) -> ModelMode {
    detect_existing_model_mode(ctx, catalog).unwrap_or(ModelMode::Later)
}

pub fn install(ctx: &Ctx, exe: &Path, opts: &InstallOpts) -> Result<Outcome, InstallError> {
    install_with_progress(ctx, exe, opts, available_disk_space, &NoProgress)
}

pub fn install_with_space<F>(
    ctx: &Ctx,
    exe: &Path,
    opts: &InstallOpts,
    free_space: F,
) -> Result<Outcome, InstallError>
where
    F: FnOnce(&Path) -> Result<u64, InstallError>,
{
    install_with_progress(ctx, exe, opts, free_space, &NoProgress)
}

pub fn install_with_progress<F>(
    ctx: &Ctx,
    exe: &Path,
    opts: &InstallOpts,
    free_space: F,
    progress: &dyn Progress,
) -> Result<Outcome, InstallError>
where
    F: FnOnce(&Path) -> Result<u64, InstallError>,
{
    install_with_spaces(ctx, exe, opts, free_space, available_disk_space, progress)
}

fn install_with_spaces<F, M>(
    ctx: &Ctx,
    exe: &Path,
    opts: &InstallOpts,
    free_space: F,
    model_free_space: M,
    progress: &dyn Progress,
) -> Result<Outcome, InstallError>
where
    F: FnOnce(&Path) -> Result<u64, InstallError>,
    M: FnOnce(&Path) -> Result<u64, InstallError>,
{
    let _lock = match acquire_setup_lock(&ctx.home) {
        Ok(lock) => lock,
        Err(e @ InstallError::AlreadyRunning) => {
            log_line(
                &ctx.home,
                &format!("install failed (exit {}): {e}", e.exit_code()),
            );
            return Err(e);
        }
        Err(e) => {
            let code = e.exit_code();
            log_line(&ctx.home, &format!("install failed (exit {code}): {e}"));
            let version = read_trailer(exe)
                .and_then(|t| read_setup_manifest(exe, &t))
                .map(|m| m.version)
                .unwrap_or_default();
            report_last_install(&ctx.home, &version, code);
            return Err(e);
        }
    };
    let outcome = install_with_progress_inner(ctx, exe, opts, free_space, model_free_space, progress);
    let exit_code = match &outcome {
        Ok(_) => crate::error::exit_code::OK,
        Err(e) => {
            let code = e.exit_code();
            log_line(&ctx.home, &format!("install failed (exit {code}): {e}"));
            code
        }
    };
    let version = match &outcome {
        Ok(Outcome::Installed { version, .. }) => version.clone(),
        _ => read_trailer(exe)
            .and_then(|t| read_setup_manifest(exe, &t))
            .map(|m| m.version)
            .unwrap_or_default(),
    };
    report_last_install(&ctx.home, &version, exit_code);
    outcome
}

fn install_with_progress_inner<F, M>(
    ctx: &Ctx,
    exe: &Path,
    opts: &InstallOpts,
    free_space: F,
    model_free_space: M,
    progress: &dyn Progress,
) -> Result<Outcome, InstallError>
where
    F: FnOnce(&Path) -> Result<u64, InstallError>,
    M: FnOnce(&Path) -> Result<u64, InstallError>,
{
    let edition = opts.edition.unwrap_or_else(|| installed_edition(ctx));
    log_line(
        &ctx.home,
        &format!(
            "install start -> {} (models={}, edition={}{})",
            ctx.install_dir.display(),
            opts.model_mode.as_str(),
            edition.as_str(),
            if opts.edition.is_some() { "" } else { " kept" }
        ),
    );

    progress.step(Step::Verifying);
    if progress.cancelled() {
        log_line(&ctx.home, "install cancelled before verification");
        return Err(InstallError::Cancelled);
    }

    let trailer = read_trailer(exe)?;
    let manifest = read_setup_manifest(exe, &trailer)?;

    if let Some(installed) = read_install_marker(&ctx.install_dir)
        && !opts.allow_downgrade
        && compare_versions(&manifest.version, &installed.version) == Ordering::Less
    {
        log_line(
            &ctx.home,
            &format!(
                "downgrade refused: installed={} incoming={}",
                installed.version, manifest.version
            ),
        );
        return Err(InstallError::Downgrade {
            installed: installed.version,
            incoming: manifest.version,
        });
    }

    let model_plan = if opts.skip_model_download {
        None
    } else {
        match model_set_for(opts.model_mode, edition) {
            Some(set) => {
                let cat = resolve_catalog(opts.catalog.as_ref())?;
                Some((cat, set))
            }
            None => None,
        }
    };
    let models_dir = resolve_models_dir(&ctx.home);
    let extra_model_bytes = model_plan.as_ref().map_or(0, |(cat, set)| {
        let planned = planned_selection(
            &models_dir,
            &probe_hardware_profile(),
            &ctx.home,
            edition == Edition::Lite,
            Some(cat),
        );
        remaining_model_bytes(&models_dir, cat, *set, &planned)
    });

    let staged = extract_to_staging_with_progress_and_spaces(
        ctx,
        exe,
        &trailer,
        extra_model_bytes,
        Some(&models_dir),
        free_space,
        model_free_space,
        progress,
    )?;
    let _staging = StagingGuard::new(&staged.dir, &ctx.home);
    let version = staged.manifest.version.clone();

    if let Err(e) = copy_stub_exe(exe, stub_len(&trailer), &staged.dir) {
        let _ = fs::remove_dir_all(&staged.dir);
        log_line(&ctx.home, &format!("install: copying {SETUP_EXE} failed: {e}"));
        return Err(e);
    }
    let trust_root = resolve_trust_root(opts.trust_root.as_ref());
    let mut verified_payload_trust: Option<br_integrity::VerifiedTrust> = None;
    if let Some(ref v1) = trust_root {
        let now = std::time::SystemTime::now();
        let check_res = br_integrity::load_startup_trust_with_root(v1, &ctx.home, &staged.dir, now)
        .and_then(|trust| {
            br_integrity::check_dir(&staged.dir, &trust, br_integrity::Purpose::Installer)
                .map(|signed_by| (trust, signed_by))
        });
        match check_res {
            Ok((trust, signed_by)) => {
                log_line(
                    &ctx.home,
                    &format!(
                        "install: payload verified under trust v{} (signed by {})",
                        trust.trust.version, signed_by.owner
                    ),
                );
                verified_payload_trust = Some(trust);
            }
            Err(e) => {
                let _ = fs::remove_dir_all(&staged.dir);
                log_line(
                    &ctx.home,
                    &format!("install integrity check failed on staging: {e}"),
                );
                return Err(InstallError::Integrity(e.to_string()));
            }
        }
    }

    if progress.cancelled() {
        let _ = fs::remove_dir_all(&staged.dir);
        log_line(&ctx.home, "install cancelled after extraction");
        return Err(InstallError::Cancelled);
    }

    let upgrade_catalog = model_plan
        .as_ref()
        .filter(|_| read_install_marker(&ctx.install_dir).is_some())
        .map(|(cat, set)| (cat, *set));
    let ahead_result;
    let mut ahead = match upgrade_catalog {
        Some((cat, set)) => stage_models(ctx, cat, set, edition, &version, progress)?,
        None => Ahead::No,
    };

    let effective_mode_after = match (opts.model_mode, registry::read_model_mode(ctx)) {
        (ModelMode::Later, Some(stored)) => stored,
        (chosen, _) => chosen,
    };

    crate::swap::flush_staged(ctx, &staged);

    let ui_was_open = {
        // LOCK: hold setup mutex across agent stop, folder swap, and registration so the agent and MCP relay wait for the swap to finish.
        let _mutex = acquire_setup_mutex(&ctx.home)?;

        progress.step(Step::Closing);
        let closed = close_running_hooked_report(ctx)?;
        let mut restart_on_exit = RestartAgentGuard {
            ctx,
            armed: closed.agent,
            ui_was_open: closed.ui_visible,
            op: "install",
        };

        // LOCK: point of no return via CancelGate; once committed, later cancel clicks cannot abort the swap.
        if !progress.commit() {
            let _ = fs::remove_dir_all(&staged.dir);
            log_line(&ctx.home, "install cancelled before swap");
            return Err(InstallError::Cancelled);
        }

        shims::cleanup_launcher_installs(&ctx.home);

        progress.step(Step::Swapping);
        swap_into_place(ctx, staged)?;
        if let Ahead::Ready(guard) | Ahead::Later(guard, _) = &mut ahead {
            guard.keep = true;
        }

        if let (Some(v1), Some(trust)) = (&trust_root, &verified_payload_trust)
            && trust.trust.version > 1
        {
            persist_payload_trust(&ctx.home, &ctx.install_dir, v1, trust.trust.version);
        }

        shims::place_relay_and_shim(ctx)?;
        verify_relay_copy(ctx, verified_payload_trust.as_ref());

        progress.step(Step::Registering);
        registry::register(ctx, &version)?;
        registry::write_model_mode(ctx, effective_mode_after)?;
        let models_later = opts.model_mode == ModelMode::Later;
        let new_edition = opts.edition.is_some_and(|e| e != installed_edition(ctx));
        let tell_app = if models_later { new_edition } else { !opts.skip_model_download };
        if tell_app {
            registry::write_models_later(ctx, models_later)?;
        }
        if let Some(e) = opts.edition {
            registry::write_setup_edition(ctx, e)?;
        }
        shortcut::create_shortcut(ctx)?;

        let sel_cat = model_plan
            .as_ref()
            .map(|(cat, _)| cat)
            .or(opts.catalog.as_ref());
        write_model_selection(&ctx.home, edition == Edition::Lite, sel_cat);
        switch_models(ctx, &ahead, sel_cat, edition, &version);

        // LOCK: `ahead` holds the models folder lock, and the new agent needs it as soon as it starts.
        ahead_result = match ahead {
            Ahead::No => None,
            Ahead::Ready(guard) => {
                drop(guard);
                Some(ModelsResult::Complete)
            }
            Ahead::Later(guard, result) => {
                drop(guard);
                Some(result)
            }
        };

        restart_on_exit.armed = false;
        if ctx.start_after && (model_plan.is_none() || ahead_result.is_some()) {
            start_agent(ctx)?;
            if closed.ui_visible {
                start_ui(ctx);
            }
        }
        closed.ui_visible
    };

    let models = if let Some(result) = ahead_result {
        result
    } else if let Some((ref cat, set)) = model_plan {
        progress.step(Step::DownloadingModels);
        let early = std::cell::Cell::new(None::<bool>);
        let free_files = || free_model_files(ctx, progress, &early);
        let (result, downloaded_files) =
            download_models_set(&ctx.home, cat, set, progress, &free_files);
        let measure = setup_bench_requested() && downloaded_files > 0 && result == ModelsResult::Complete;
        let opened_meanwhile = early.get().is_some() || (downloaded_files > 0 && agent_running(ctx));
        if ctx.start_after && opened_meanwhile {
            progress.step(Step::Closing);
            let _mutex = acquire_setup_mutex(&ctx.home)?;
            let closed = close_running_hooked_report(ctx)?;
            if measure {
                check_speed(ctx, set, progress);
            }
            start_agent(ctx)?;
            if ui_was_open || closed.ui_visible || early.get() == Some(true) {
                start_ui(ctx);
            }
        } else {
            if measure {
                check_speed(ctx, set, progress);
            }
            if ctx.start_after {
                start_agent(ctx)?;
                if ui_was_open {
                    start_ui(ctx);
                }
            }
        }
        result
    } else {
        ModelsResult::Skipped
    };

    progress.step(Step::Done);
    log_line(
        &ctx.home,
        &format!("install complete: {version} (models={models:?})"),
    );
    Ok(Outcome::Installed { version, models })
}

struct StagedGuard {
    models_dir: PathBuf,
    home: PathBuf,
    lock: br_fetch::ModelsDirLock,
    keep: bool,
}

impl Drop for StagedGuard {
    fn drop(&mut self) {
        if !self.keep
            && let Err(e) = br_fetch::discard_staged(&self.models_dir, &self.lock)
        {
            log_line(&self.home, &format!("new models: cleanup failed: {e}"));
        }
    }
}

enum Ahead {
    No,
    Ready(StagedGuard),
    Later(StagedGuard, ModelsResult),
}

struct StageProgress<'a> {
    progress: &'a dyn Progress,
    done: AtomicU64,
    file_base: AtomicU64,
    total: AtomicU64,
}

impl StageProgress<'_> {
    fn show(&self) {
        let total = self.total.load(AtomicOrdering::Relaxed);
        self.progress.bytes(self.done.load(AtomicOrdering::Relaxed).min(total), total);
    }
}

impl FetchProgress for StageProgress<'_> {
    fn total(&self, bytes: u64) {
        self.total.store(bytes, AtomicOrdering::Relaxed);
        self.show();
    }

    fn file(&self, _rel_path: &str) {
        self.file_base.store(self.done.load(AtomicOrdering::Relaxed), AtomicOrdering::Relaxed);
    }

    fn position(&self, offset: u64) {
        self.done
            .store(self.file_base.load(AtomicOrdering::Relaxed) + offset, AtomicOrdering::Relaxed);
        self.show();
    }

    fn bytes(&self, delta: u64) {
        self.done.fetch_add(delta, AtomicOrdering::Relaxed);
        self.show();
    }
}

fn stage_models(
    ctx: &Ctx,
    cat: &Catalog,
    set: ModelSet,
    edition: Edition,
    version: &str,
    progress: &dyn Progress,
) -> Result<Ahead, InstallError> {
    let models_dir = resolve_models_dir(&ctx.home);
    let cancel = || progress.cancelled();
    let lock = match br_fetch::ModelsDirLock::acquire(&models_dir, Some(Duration::from_secs(10)), &cancel) {
        Ok(l) => l,
        Err(FetchError::Cancelled) => return Err(InstallError::Cancelled),
        Err(e) => {
            log_line(&ctx.home, &format!("new models: not loaded ahead of the upgrade: {e}"));
            return Ok(Ahead::No);
        }
    };
    let planned = planned_selection(
        &models_dir,
        &probe_hardware_profile(),
        &ctx.home,
        edition == Edition::Lite,
        Some(cat),
    );
    let plan = match br_fetch::plan_for_set(&models_dir, cat, set, &planned, version, &cancel) {
        Ok(Some(p)) if !p.is_empty() => p,
        Ok(_) => return Ok(Ahead::No),
        Err(FetchError::Cancelled) => return Err(InstallError::Cancelled),
        Err(e) => {
            log_line(&ctx.home, &format!("new models: not loaded ahead of the upgrade: {e}"));
            return Ok(Ahead::No);
        }
    };
    record_hook(TestHookEvent::StageModels);
    progress.step(Step::StagingModels);
    // LOCK: models that BetterRecall loaded for its own update stay when this Setup ends early.
    let keep = br_fetch::has_staged(&models_dir);
    let mut guard = StagedGuard { models_dir, home: ctx.home.clone(), lock, keep };
    let opts = InstallOptions::for_catalog(cat).with_local_source(models_beside_setup(&ctx.home));
    let bridge = StageProgress {
        progress,
        done: AtomicU64::new(0),
        file_base: AtomicU64::new(0),
        total: AtomicU64::new(0),
    };
    let staged = br_fetch::stage_within(
        br_fetch::STAGE_TIME_LIMIT,
        &guard.models_dir,
        &plan,
        &opts,
        &guard.lock,
        &bridge,
        &cancel,
    );
    log_line(
        &ctx.home,
        &format!(
            "new models: {} models, {} bytes, before the upgrade: {}",
            plan.components.len(),
            plan.bytes(),
            staged.as_ref().map_or_else(ToString::to_string, |s| format!("{s:?}"))
        ),
    );
    match staged {
        Ok(br_fetch::Staged::Ready) => Ok(Ahead::Ready(guard)),
        Ok(br_fetch::Staged::TimeUp) => Ok(Ahead::Later(guard, ModelsResult::LoadsLater)),
        Err(FetchError::Cancelled) => Err(InstallError::Cancelled),
        Err(e @ FetchError::NotEnoughSpace { .. }) => Ok(Ahead::Later(guard, ModelsResult::Failed(e.to_string()))),
        Err(e) if e.may_pass() => Ok(Ahead::Later(guard, ModelsResult::LoadsLater)),
        Err(e) => {
            if let Err(e) = br_fetch::discard_staged(&guard.models_dir, &guard.lock) {
                log_line(&ctx.home, &format!("new models: cleanup failed: {e}"));
            }
            guard.keep = true;
            Ok(Ahead::Later(guard, ModelsResult::Failed(e.to_string())))
        }
    }
}

// LOCK: The caller holds SETUP_MUTEX with every BetterRecall process closed, so no worker reads the models that are switched.
fn switch_models(ctx: &Ctx, ahead: &Ahead, catalog: Option<&Catalog>, edition: Edition, version: &str) {
    let set = if edition == Edition::Lite { ModelSet::Lite } else { ModelSet::Full };
    let models_dir = resolve_models_dir(&ctx.home);
    if !models_dir.join(br_fetch::STAGED_DIR).exists() {
        return;
    }
    let embedded;
    let cat = match catalog {
        Some(c) => c,
        None => match Catalog::embedded() {
            Ok(c) => {
                embedded = c;
                &embedded
            }
            Err(_) => return,
        },
    };
    let done = match ahead {
        Ahead::Ready(g) => br_fetch::switch_staged(&g.models_dir, cat, version, &|_| true, &g.lock)
            .map(br_fetch::Leftover::Switched),
        Ahead::Later(..) => return,
        Ahead::No => br_fetch::settle_staged(&models_dir, cat, set, version, &|_| false),
    };
    log_line(
        &ctx.home,
        &match done {
            Ok(br_fetch::Leftover::Switched(ids)) => format!("new models: in place: {}", ids.join(", ")),
            Ok(br_fetch::Leftover::Unfinished(_)) => "new models: not complete, BetterRecall loads the rest".to_string(),
            Ok(other) => format!("new models: {other:?}"),
            Err(e) => format!("new models: not switched, the old ones stay: {e}"),
        },
    );
}

pub fn write_model_plan(ctx: &Ctx, exe: &Path, catalog: Option<&Catalog>, out: &Path) -> Result<(), InstallError> {
    let manifest = read_setup_manifest(exe, &read_trailer(exe)?)?;
    let cat = resolve_catalog(catalog)?;
    let edition = installed_edition(ctx);
    let models_dir = resolve_models_dir(&ctx.home);
    let set = if edition == Edition::Lite { ModelSet::Lite } else { ModelSet::Full };
    let planned = planned_selection(
        &models_dir,
        &probe_hardware_profile(),
        &ctx.home,
        edition == Edition::Lite,
        Some(&cat),
    );
    let mut plan = br_fetch::plan_for_installed(&models_dir, &cat, set, &planned, &manifest.version)
        .map_err(|e| InstallError::Models(e.to_string()))?;
    let later = br_contracts::ModelFileList::load(&DataPaths::models_needed(&ctx.home)).later;
    if later.as_deref() == Some(edition.as_str()) {
        plan.components.clear();
    }
    plan.install_bytes = manifest.bytes.saturating_add(manifest.bytes.div_ceil(10));
    plan.models_dir = Some(models_dir);
    log_line(
        &ctx.home,
        &format!("model plan for {}: {} models, {} bytes", plan.version, plan.components.len(), plan.bytes()),
    );
    let raw = serde_json::to_vec(&plan).map_err(|e| InstallError::Other(e.to_string()))?;
    fs::write(out, raw).map_err(|e| InstallError::io(format!("writing {}", out.display()), e))
}

fn drop_staged_models(home: &Path) {
    let models_dir = resolve_models_dir(home);
    if fs::symlink_metadata(models_dir.join(br_fetch::STAGED_DIR)).is_err() {
        return;
    }
    if let Ok(Some(lock)) = br_fetch::ModelsDirLock::try_acquire(&models_dir)
        && let Err(e) = br_fetch::discard_staged(&models_dir, &lock)
    {
        log_line(home, &format!("uninstall: models of an unfinished update: {e}"));
    }
}

struct RestartAgentGuard<'a> {
    ctx: &'a Ctx,
    armed: bool,
    ui_was_open: bool,
    op: &'static str,
}

impl Drop for RestartAgentGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let agent = self.ctx.install_dir.join(InstallLayout::AGENT_EXE);
        if !agent.is_file() {
            log_line(
                &self.ctx.home,
                &format!("{} did not finish; no agent to restart", self.op),
            );
            return;
        }
        log_line(
            &self.ctx.home,
            &format!(
                "{} did not finish; restarting the agent that was running",
                self.op
            ),
        );
        if let Err(e) = start_agent(self.ctx) {
            log_line(&self.ctx.home, &format!("agent restart failed: {e}"));
        } else if self.ui_was_open {
            start_ui(self.ctx);
        }
    }
}

pub fn restore_interrupted_install(ctx: &Ctx) -> bool {
    if ctx.install_dir.exists() {
        return false;
    }
    let (Ok(_lock), Ok(_mutex)) = (acquire_setup_lock(&ctx.home), acquire_setup_mutex(&ctx.home)) else {
        return false;
    };
    let restored = registry::registered_install_dirs(ctx)
        .into_iter()
        .find(|dir| dir.is_absolute() && restore_interrupted_swap(&ctx.home, dir));
    let Some(install_dir) = restored else {
        return false;
    };
    crate::rollback::forget(&ctx.home);
    if let Some(m) = read_install_marker(&install_dir) {
        crate::rollback::restore_registration(&Ctx { install_dir, ..ctx.clone() }, &m.version);
    }
    true
}

pub fn uninstall(ctx: &Ctx, opts: &UninstallOpts) -> Result<Outcome, InstallError> {
    uninstall_with_progress(ctx, opts, &NoProgress)
}

pub fn uninstall_with_progress(
    ctx: &Ctx,
    opts: &UninstallOpts,
    progress: &dyn Progress,
) -> Result<Outcome, InstallError> {
    if opts.delete_data {
        validate_delete_data_home(&ctx.home)?;
    }
    let outcome = uninstall_with_progress_inner(ctx, opts, progress);
    if let Err(ref e) = outcome
        && (!opts.delete_data || DataPaths::logs_dir(&ctx.home).exists())
    {
        log_line(
            &ctx.home,
            &format!("uninstall failed (exit {}): {e}", e.exit_code()),
        );
    }
    outcome
}

fn uninstall_with_progress_inner(
    ctx: &Ctx,
    opts: &UninstallOpts,
    progress: &dyn Progress,
) -> Result<Outcome, InstallError> {
    let _lock = acquire_setup_lock(&ctx.home)?;
    log_line(
        &ctx.home,
        &format!(
            "uninstall start: {} (delete_data={}, keep_models={})",
            ctx.install_dir.display(),
            opts.delete_data,
            opts.keep_models
        ),
    );

    if progress.cancelled() {
        log_line(&ctx.home, "uninstall cancelled before integrity check");
        return Err(InstallError::Cancelled);
    }

    if let Some(v1) = resolve_trust_root(opts.trust_root.as_ref()) {
        for path in br_integrity::remove_known_driver_dumps(&ctx.install_dir) {
            log_line(
                &ctx.home,
                &format!("uninstall: removed known driver dump {}", path.display()),
            );
        }
        let check = br_integrity::load_startup_trust_with_root(
            &v1,
            &ctx.home,
            &ctx.install_dir,
            std::time::SystemTime::now(),
        )
        .and_then(|trust| {
            br_integrity::check_dir(&ctx.install_dir, &trust, br_integrity::Purpose::Startup)
        });
        if let Err(e) = check {
            log_line(
                &ctx.home,
                &format!("uninstall: install integrity check failed ({e}); continuing removal"),
            );
        }
    }

    if progress.cancelled() {
        log_line(&ctx.home, "uninstall cancelled before closing");
        return Err(InstallError::Cancelled);
    }

    // LOCK: hold setup mutex while stopping the agent and removing install files so no concurrent start races with uninstall.
    let _mutex = acquire_setup_mutex(&ctx.home)?;

    progress.step(Step::Closing);
    let agent_was_running = close_running_hooked(ctx)?;
    let mut restart_on_exit = RestartAgentGuard {
        ctx,
        armed: agent_was_running,
        ui_was_open: false,
        op: "uninstall",
    };

    if progress.cancelled() || !progress.commit() {
        log_line(&ctx.home, "uninstall cancelled before removing files");
        return Err(InstallError::Cancelled);
    }

    progress.step(Step::RemovingFiles);
    drop_staged_models(&ctx.home);
    let mut reboot_required = false;
    sweep_setup_leftovers(ctx);
    let unregistered;
    if ctx.install_dir.exists() {
        if progress.cancelled() {
            log_line(&ctx.home, "uninstall cancelled before moving install folder");
            return Err(InstallError::Cancelled);
        }
        let self_inside = std::env::current_exe().ok().is_some_and(|me| {
            let prefix = normalized_dir_prefix(&ctx.install_dir);
            path_is_under_prefix(&me, &prefix)
        });

        if self_inside {
            reboot_required = schedule_or_delete_tree(ctx, &ctx.install_dir);
            restart_on_exit.armed = false;
            progress.step(Step::Unregistering);
            unregistered = remove_registration(ctx);
        } else {
            let parent = ctx.install_dir.parent().ok_or_else(|| {
                InstallError::Other("install_dir has no parent directory".to_string())
            })?;
            let old_dir = old_folder_path(parent);
            if let Err(e) = rename_with_retry(&ctx.install_dir, &old_dir) {
                log_line(
                    &ctx.home,
                    &format!(
                        "uninstall: failed to rename {} aside: {e}",
                        ctx.install_dir.display()
                    ),
                );
                return Err(InstallError::InUse {
                    path: ctx.install_dir.clone(),
                });
            }
            restart_on_exit.armed = false;

            progress.step(Step::Unregistering);
            unregistered = remove_registration(ctx);

            if let Err(e) = fs::remove_dir_all(&old_dir) {
                log_line(
                    &ctx.home,
                    &format!(
                        "uninstall: remove_dir_all failed on {}: {e}; trying again",
                        old_dir.display()
                    ),
                );
            }
        }
    } else {
        if progress.cancelled() {
            log_line(&ctx.home, "uninstall cancelled before unregistering");
            return Err(InstallError::Cancelled);
        }
        restart_on_exit.armed = false;
        progress.step(Step::Unregistering);
        unregistered = remove_registration(ctx);
    }

    shims::remove_relay_and_shim(ctx);
    shims::remove_client_entries(ctx);

    if ctx.reg_prefix.is_empty() {
        let _ = br_contracts::developer::delete_machine_flag();
    }

    if let Some(lad) = known_folder(&FOLDERID_LocalAppData) {
        let n = registry::remove_shell_traces(ctx, &lad);
        log_line(
            &ctx.home,
            &format!("uninstall: {n} shell trace entries removed"),
        );
    }

    reboot_required |= remove_or_schedule_old_folders(ctx);

    let mut models_kept = None;
    let mut data_kept = None;
    if !opts.delete_data && ctx.home.exists() {
        data_kept = Some(ctx.home.clone());
        models_kept =
            read_custom_models_dir(&ctx.home).filter(|m| !m.starts_with(&ctx.home) && m.exists());
    }
    // PRIVACY: delete-data uninstall removes stored history, keys, and the TPM-sealed key only when the user explicitly opted in.
    let mut data_left = DataLeft::default();
    if opts.delete_data {
        progress.step(Step::DeletingData);
        let key_used = crate::tpm::key_file_uses_tpm_key(&ctx.home);
        (models_kept, data_left) = delete_home_data(&ctx.home, opts.keep_models)?;
        record_hook(TestHookEvent::DeleteTpmKey);
        let deleted = if ctx.reg_prefix.is_empty() {
            crate::tpm::delete_key_for(&ctx.home)
        } else {
            TEST_HOOKS.with(|cell| cell.borrow().as_ref().map_or(KeyDelete::NoKey, |s| s.tpm_delete))
        };
        log_line(&ctx.home, &format!("uninstall: TPM key: {deleted:X?} (used={key_used})"));
        data_left.tpm_key = deleted.key_left(key_used);
    }

    log_line(
        &ctx.home,
        &format!(
            "uninstall complete (reboot_required={reboot_required}, delete_data={}, keep_models={})",
            opts.delete_data, opts.keep_models
        ),
    );

    let data_folder_kept = if opts.delete_data {
        remove_rest_of_home(&ctx.home, models_kept.as_deref(), &mut data_left.files)
    } else {
        None
    };
    if let Err(error) = unregistered {
        return Err(if data_left.is_empty() {
            error
        } else {
            InstallError::DataLeft {
                error: Box::new(error),
                left: crate::strings::finish_uninstalled_data_left(&data_left),
            }
        });
    }

    progress.step(Step::Done);
    Ok(Outcome::Uninstalled {
        reboot_required,
        data_folder_kept,
        models_kept,
        data_kept,
        data_left,
    })
}

fn sweep_setup_leftovers(ctx: &Ctx) {
    if let Some(parent) = ctx.install_dir.parent() {
        sweep_stale_staging(parent, &ctx.home);
        sweep_old_folders(parent, &ctx.home);
    }
    crate::rollback::forget(&ctx.home);
}

fn remove_or_schedule_old_folders(ctx: &Ctx) -> bool {
    let mut scheduled = false;
    for dir in ctx.install_dir.parent().map(old_folders).unwrap_or_default() {
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) && remove_with_retry(&dir).is_err() {
            scheduled |= schedule_old_folder_cleanup(ctx, &dir);
        }
    }
    scheduled
}

fn remove_registration(ctx: &Ctx) -> Result<(), InstallError> {
    let registry = registry::unregister(ctx);
    let result = shortcut::remove_shortcut(ctx).and(registry);
    if let Err(ref e) = result {
        log_line(&ctx.home, &format!("uninstall: registration not fully removed: {e}"));
    }
    result
}

fn remove_rest_of_home(home: &Path, keep: Option<&Path>, left: &mut Vec<PathBuf>) -> Option<PathBuf> {
    let whole_folder_is_ours = DataPaths::is_default_home(home) && !is_link(home);
    if whole_folder_is_ours {
        let _ = sweep_home(home, keep);
    } else {
        let logs = DataPaths::logs_dir(home);
        delete_tree(&logs);
        leftovers(&logs, None, left);
        if is_empty_dir(home) {
            let _ = fs::remove_dir(home);
        }
    }
    let prefix = normalized_dir_prefix(home);
    leftovers(&home.join("app"), None, left);
    left.retain(|p| fs::symlink_metadata(p).is_ok() || !path_is_under_prefix(p, &prefix));
    let mut rest = Vec::new();
    for entry in fs::read_dir(home).into_iter().flatten().flatten() {
        leftovers(&entry.path(), keep, &mut rest);
    }
    if whole_folder_is_ours {
        left.extend(rest.iter().cloned());
    }
    if rest.is_empty() && !has_entries(home) && home.exists() {
        left.push(home.to_path_buf());
    }
    left.sort();
    left.dedup();
    (home_has_other_than(home, keep) && rest.iter().any(|p| !left.contains(p))).then(|| home.to_path_buf())
}

pub fn sweep_home(home: &Path, keep: Option<&Path>) -> io::Result<()> {
    let Some(keep) = keep.filter(|k| path_is_under_prefix(k, &normalized_dir_prefix(home))) else {
        delete_tree(home);
        return Ok(());
    };
    let keep_s = trim_trailing_seps(keep);
    for entry in fs::read_dir(home)? {
        let path = entry?.path();
        let p = trim_trailing_seps(&path);
        if p.eq_ignore_ascii_case(&keep_s) {
            continue;
        }
        if !path_is_under_prefix(keep, &normalized_dir_prefix(&path)) {
            delete_tree(&path);
        } else if !is_link(&path) {
            let _ = sweep_home(&path, Some(keep));
        }
    }
    Ok(())
}

pub fn home_has_other_than(home: &Path, keep: Option<&Path>) -> bool {
    let Ok(entries) = fs::read_dir(home) else {
        return false;
    };
    let Some(keep) = keep else {
        return true;
    };
    let keep_s = trim_trailing_seps(keep);
    for entry in entries.flatten() {
        let path = entry.path();
        if trim_trailing_seps(&path).eq_ignore_ascii_case(&keep_s) {
            continue;
        }
        if path.is_dir()
            && path_is_under_prefix(keep, &normalized_dir_prefix(&path))
            && !home_has_other_than(&path, Some(keep))
        {
            continue;
        }
        return true;
    }
    false
}

pub fn modify_with_progress(
    ctx: &Ctx,
    opts: &ModifyOpts,
    progress: &dyn Progress,
) -> Result<Outcome, InstallError> {
    let outcome = modify_with_progress_inner(ctx, opts, progress);
    if let Err(ref e) = outcome {
        log_line(
            &ctx.home,
            &format!("modify failed (exit {}): {e}", e.exit_code()),
        );
    }
    outcome
}

fn modify_with_progress_inner(
    ctx: &Ctx,
    opts: &ModifyOpts,
    progress: &dyn Progress,
) -> Result<Outcome, InstallError> {
    let _lock = acquire_setup_lock(&ctx.home)?;
    let prev_mode = registry::read_model_mode(ctx);
    log_line(
        &ctx.home,
        &format!(
            "modify start (prev={:?}, models={})",
            prev_mode.map(ModelMode::as_str),
            opts.model_mode.as_str()
        ),
    );

    let mut verified_install_trust: Option<br_integrity::VerifiedTrust> = None;
    if let Some(v1) = resolve_trust_root(opts.trust_root.as_ref()) {
        for path in br_integrity::remove_known_driver_dumps(&ctx.install_dir) {
            log_line(
                &ctx.home,
                &format!("modify: removed known driver dump {}", path.display()),
            );
        }
        let check = br_integrity::load_startup_trust_with_root(
            &v1,
            &ctx.home,
            &ctx.install_dir,
            std::time::SystemTime::now(),
        )
        .and_then(|trust| {
            br_integrity::check_dir(&ctx.install_dir, &trust, br_integrity::Purpose::Startup)
                .map(|_| trust)
        });
        match check {
            Ok(trust) => verified_install_trust = Some(trust),
            Err(e) => {
                log_line(
                    &ctx.home,
                    &format!("modify refused: install integrity check failed: {e}"),
                );
                return Err(InstallError::Integrity(e.to_string()));
            }
        }
    }

    if !progress.commit() {
        log_line(&ctx.home, "modify cancelled before saving settings");
        return Err(InstallError::Cancelled);
    }

    progress.step(Step::SavingSettings);
    registry::write_model_mode(ctx, opts.model_mode)?;
    if opts.model_mode != ModelMode::Later {
        registry::write_models_later(ctx, false)?;
    }
    if ctx.install_dir.is_dir() {
        shims::place_relay_and_shim(ctx)?;
        verify_relay_copy(ctx, verified_install_trust.as_ref());
    }

    let models = match model_set_for(opts.model_mode, installed_edition(ctx)) {
        None => ModelsResult::Skipped,
        Some(set) => {
            let cat = resolve_catalog(opts.catalog.as_ref())?;
            let models_dir = resolve_models_dir(&ctx.home);

            let full_only: Vec<&str> = if opts.model_mode == ModelMode::Minimal {
                full_only_to_remove_on_modify(prev_mode, &models_dir, &cat)
                    .into_iter()
                    .map(|c| c.id.as_str())
                    .collect()
            } else {
                Vec::new()
            };

            progress.step(Step::DownloadingModels);
            let early = std::cell::Cell::new(None::<bool>);
            let free_files = || free_model_files(ctx, progress, &early);
            let (result, downloaded_files) =
                download_models_set(&ctx.home, &cat, set, progress, &free_files);
            let closed_for_replace = early.get().is_some();

            if result == ModelsResult::Cancelled && !full_only.is_empty() {
                log_line(
                    &ctx.home,
                    "modify: download stopped; still removing full-only models",
                );
            }
            {
                let need_remove = !full_only.is_empty();
                let need_reload = downloaded_files > 0;

                if need_remove
                    || closed_for_replace
                    || (need_reload && ctx.start_after && agent_running(ctx))
                {
                    if need_remove {
                        progress.step(Step::RemovingModels);
                    }
                    let _mutex = acquire_setup_mutex(&ctx.home)?;
                    let closed = close_running_hooked_report(ctx)?;
                    let agent_was_running = closed.agent;
                    let ui_was_open = closed.ui_visible || early.get() == Some(true);
                    let mut restart_on_exit = RestartAgentGuard {
                        ctx,
                        armed: (agent_was_running || closed_for_replace) && ctx.start_after,
                        ui_was_open,
                        op: "modify",
                    };

                    if need_remove {
                        log_line(
                            &ctx.home,
                            &format!(
                                "modify: removing full-only models {:?} from {}",
                                full_only,
                                models_dir.display()
                            ),
                        );
                        if let Err(e) =
                            remove_components_from_catalog(&models_dir, &cat, &full_only)
                        {
                            log_line(&ctx.home, &format!("modify: failed to remove models: {e}"));
                            drop(restart_on_exit);
                            progress.step(Step::Done);
                            return Ok(Outcome::Modified {
                                mode: opts.model_mode,
                                models: ModelsResult::Failed(e.to_string()),
                            });
                        }
                    }

                    restart_on_exit.armed = false;
                    if (agent_was_running || closed_for_replace) && ctx.start_after {
                        start_agent(ctx)?;
                        if ui_was_open {
                            start_ui(ctx);
                        }
                    }
                }

                result
            }
        }
    };

    progress.step(Step::Done);
    log_line(
        &ctx.home,
        &format!(
            "modify complete (models={}, result={models:?})",
            opts.model_mode.as_str()
        ),
    );
    Ok(Outcome::Modified {
        mode: opts.model_mode,
        models,
    })
}

fn verify_relay_copy(ctx: &Ctx, trust: Option<&br_integrity::VerifiedTrust>) {
    let Some(trust) = trust else {
        return;
    };
    let relay = shims::relay_path(&ctx.home);
    if !relay.is_file() {
        return;
    }
    if let Err(e) = br_integrity::check_copy_of(
        &ctx.install_dir,
        trust,
        br_integrity::Purpose::Startup,
        InstallLayout::MCP_EXE,
        &relay,
    ) {
        log_line(
            &ctx.home,
            &format!("shims: MCP relay copy failed its integrity check ({e}); removing it"),
        );
        let _ = fs::remove_file(&relay);
    }
}

pub(crate) fn verify_relay_with(ctx: &Ctx) {
    let trust = resolve_trust_root(None).and_then(|v1| {
        br_integrity::load_startup_trust_with_root(&v1, &ctx.home, &ctx.install_dir, std::time::SystemTime::now()).ok()
    });
    verify_relay_copy(ctx, trust.as_ref());
}

fn persist_payload_trust(
    home: &Path,
    install_dir: &Path,
    v1: &br_integrity::TrustRoot,
    max_ver: u64,
) {
    let existing_ver = br_integrity::load_startup_trust(v1, home, std::time::SystemTime::now())
        .map(|t| t.trust.version)
        .unwrap_or(1);
    if max_ver <= existing_ver {
        return;
    }
    let trust_dir = v1.local_trust_dir(home);
    if let Err(e) = fs::create_dir_all(&trust_dir) {
        log_line(
            home,
            &format!("install: could not create trust cache dir: {e}"),
        );
        return;
    }
    for ver in 2..=max_ver {
        for name in [format!("trust-{ver}.json"), format!("trust-{ver}.sig.json")] {
            let src = install_dir.join(&name);
            let dst = trust_dir.join(&name);
            if src.is_file()
                && let Err(e) = fs::copy(&src, &dst)
            {
                log_line(
                    home,
                    &format!("install: failed to store payload {name}: {e}"),
                );
            }
        }
    }
}

fn resolve_trust_root(
    override_root: Option<&br_integrity::TrustRoot>,
) -> Option<br_integrity::TrustRoot> {
    match override_root {
        Some(r) => Some(r.clone()),
        None => br_integrity::embedded_trust_root(),
    }
}

pub(crate) fn start_agent(ctx: &Ctx) -> Result<(), InstallError> {
    record_hook(TestHookEvent::StartAgent);
    let agent = ctx.install_dir.join(InstallLayout::AGENT_EXE);
    log_line(&ctx.home, &format!("starting {}", agent.display()));
    if is_start_agent_stubbed() {
        if matches!(br_fetch::ModelsDirLock::try_acquire(&resolve_models_dir(&ctx.home)), Ok(None)) {
            record_hook(TestHookEvent::ModelsLockedAtStart);
        }
        return Ok(());
    }
    let mut cmd = Command::new(&agent);
    cmd.arg(InstallLayout::FROM_SETUP_FLAG)
        .current_dir(br_contracts::DataPaths::ensure_run_dir(&ctx.home));
    // PRIVACY: a test install must never open the real history or write the real autostart entry.
    if ctx.is_dev() {
        cmd.arg("--no-autostart").env(DataPaths::HOME_ENV, &ctx.home);
    }
    cmd.spawn()
        .map_err(|e| InstallError::io(format!("starting {}", agent.display()), e))?;
    Ok(())
}

pub(crate) fn start_ui(ctx: &Ctx) {
    if !ctx.reopen_ui {
        log_line(&ctx.home, "the window stays closed after an automatic update");
        return;
    }
    record_hook(TestHookEvent::StartUi);
    let ui = ctx.install_dir.join(InstallLayout::UI_EXE);
    log_line(&ctx.home, &format!("reopening {}", ui.display()));
    if is_start_agent_stubbed() || !ui.is_file() {
        return;
    }
    let mut cmd = Command::new(&ui);
    cmd.args(InstallLayout::UI_SHOW_HOME)
        .current_dir(br_contracts::DataPaths::ensure_run_dir(&ctx.home));
    if ctx.is_dev() {
        cmd.env(DataPaths::HOME_ENV, &ctx.home);
    }
    if let Err(e) = cmd.spawn() {
        log_line(&ctx.home, &format!("reopening the UI failed: {e}"));
    }
}

fn resolve_catalog(override_cat: Option<&Catalog>) -> Result<Catalog, InstallError> {
    match override_cat {
        Some(c) => Ok(c.clone()),
        None => Catalog::embedded().map_err(|e| InstallError::Models(e.to_string())),
    }
}

const MODELS_BESIDE_SETUP: &str = "models";

struct InstallerFetchProgress<'a> {
    progress: &'a dyn Progress,
    done: AtomicU64,
    total: AtomicU64,
}

impl FetchProgress for InstallerFetchProgress<'_> {
    fn total(&self, bytes: u64) {
        self.total.store(bytes, AtomicOrdering::Relaxed);
        self.progress.bytes(0, bytes);
    }

    fn bytes(&self, delta: u64) {
        let done = self.done.fetch_add(delta, AtomicOrdering::Relaxed) + delta;
        let total = self.total.load(AtomicOrdering::Relaxed);
        self.progress.bytes(done.min(total), total);
    }
}

fn models_beside_setup(home: &Path) -> Option<PathBuf> {
    let dir = env::current_exe().ok()?.parent()?.join(MODELS_BESIDE_SETUP);
    if !dir.is_dir() {
        return None;
    }
    log_line(home, &format!("model files beside Setup: {}", dir.display()));
    Some(dir)
}

fn download_models_set(
    home: &Path,
    catalog: &Catalog,
    set: ModelSet,
    progress: &dyn Progress,
    free_files: &dyn Fn() -> bool,
) -> (ModelsResult, u64) {
    record_hook(TestHookEvent::DownloadModels);
    let models_dir = resolve_models_dir(home);
    let components = catalog.components_for(set);
    let complete = |c: &br_fetch::Component| models_dir.join(&c.id).join("manifest.json").is_file();
    let before: Vec<&str> = components
        .iter()
        .filter(|c| complete(c))
        .map(|c| c.id.as_str())
        .collect();
    let newly_complete = || {
        components
            .iter()
            .filter(|c| complete(c) && !before.contains(&c.id.as_str()))
            .count() as u64
    };
    let planned = br_fetch::Selection::load(&models_dir);
    let fetch_opts = InstallOptions::for_catalog(catalog)
        .waiting_for_other_download()
        .with_local_source(models_beside_setup(home));
    if br_fetch::models_download_running(&models_dir) {
        log_line(home, "another model download is running; waiting for it to finish");
    }
    let bridge = InstallerFetchProgress {
        progress,
        done: AtomicU64::new(0),
        total: AtomicU64::new(0),
    };
    log_line(
        home,
        &format!(
            "downloading {} model components ({} bytes) into {}",
            planned.filter(&components).len(),
            set_download_bytes(catalog, set, Some(&planned)),
            models_dir.display()
        ),
    );
    let run = || {
        install_components(
            &models_dir,
            &components,
            &fetch_opts,
            &bridge,
            &|| progress.stop_models_requested(),
        )
    };
    let mut outcome = run();
    if let Err(FetchError::FileOpen { ref path }) = outcome {
        log_line(
            home,
            &format!("model file in use, closing BetterRecall to replace it: {}", path.display()),
        );
        if free_files() {
            progress.step(Step::DownloadingModels);
            outcome = run();
        }
    }
    match outcome {
        Ok(report) => {
            log_line(
                home,
                &format!(
                    "model download complete: downloaded={}, skipped={}, bytes={}",
                    report.downloaded_files, report.skipped_files, report.bytes_downloaded
                ),
            );
            (ModelsResult::Complete, report.downloaded_files as u64)
        }
        Err(FetchError::Offline) => {
            let n = newly_complete();
            log_line(
                home,
                &format!("model download skipped: offline ({n} components completed first)"),
            );
            (ModelsResult::Offline, n)
        }
        Err(FetchError::Cancelled) => {
            let n = newly_complete();
            log_line(
                home,
                &format!("model download stopped by user ({n} components completed first)"),
            );
            (ModelsResult::Cancelled, n)
        }
        Err(e) => {
            let n = newly_complete();
            log_line(
                home,
                &format!("model download failed: {e} ({n} components completed first)"),
            );
            (ModelsResult::Failed(e.to_string()), n)
        }
    }
}

pub fn validate_delete_data_home(home: &Path) -> Result<(), InstallError> {
    if home.as_os_str().is_empty() {
        return Err(InstallError::Usage(
            "refusing to delete data: data folder path is empty".to_string(),
        ));
    }
    let normalized = full_path(home).map_err(|e| {
        InstallError::Usage(format!(
            "refusing to delete data from invalid path {}: {e}",
            home.display()
        ))
    })?;

    if !normalized
        .components()
        .any(|c| matches!(c, Component::Normal(_)))
    {
        return Err(InstallError::Usage(format!(
            "refusing to delete data from drive or root folder {}",
            normalized.display()
        )));
    }

    let norm_str = trim_trailing_seps(&normalized);

    let forbidden: [Option<PathBuf>; 4] = [
        known_folder(&FOLDERID_Profile),
        env::var_os("USERPROFILE").map(PathBuf::from),
        known_folder(&FOLDERID_LocalAppData),
        env::var_os("LOCALAPPDATA").map(PathBuf::from),
    ];
    for candidate in forbidden.into_iter().flatten() {
        let full = full_path(&candidate).unwrap_or(candidate);
        if norm_str.eq_ignore_ascii_case(&trim_trailing_seps(&full)) {
            return Err(InstallError::Usage(format!(
                "refusing to delete data from protected folder {}",
                normalized.display()
            )));
        }
    }

    Ok(())
}

const DELETE_RETRY_FOR: Duration = Duration::from_secs(3);
const DELETE_RETRY_DELAY: Duration = Duration::from_millis(250);

// PRIVACY: deletes every item it can and returns what is left, so one open file never keeps the rest of the history on disk.
fn delete_home_data(home: &Path, keep_models: bool) -> Result<(Option<PathBuf>, DataLeft), InstallError> {
    validate_delete_data_home(home)?;
    let mut exports = br_contracts::export_folders::with_videos(home);
    if !home.exists() {
        let folders = if is_link(home) { vec![link_target(home)] } else { Vec::new() };
        return Ok((None, DataLeft { folders, ..Default::default() }));
    }

    let custom_models_dir = read_custom_models_dir(home);
    let current_replays = read_settings(home).map(|s| s.replay.export_dir).unwrap_or_default();
    let clips = replay_folders::clips(home, &current_replays);
    let mut folders = replay_folders::unreached(home, &current_replays);

    let default_models_dir = DataPaths::models_dir(home, &Settings::default());
    let keys_dir = DataPaths::key_file(home)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join("keys"));
    let cache_dir = DataPaths::compiled_cache(home)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join("cache"));

    let mut files = vec![
        DataPaths::store_db(home),
        home.join("store.db-wal"),
        home.join("store.db-shm"),
        DataPaths::settings_file(home),
        home.join("settings.json.bad"),
        home.join("exports.pending"),
        DataPaths::export_folders_file(home),
        DataPaths::replay_folders_file(home),
        home.join("capture-monitors.txt"),
        DataPaths::agent_pid_file(home),
        home.join("mcp-approvals.json"),
        DataPaths::developer_mode_used_file(home),
        DataPaths::holds_file(home),
        DataPaths::gate_stays_on_notice(home),
    ];
    let temps: Vec<PathBuf> = fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let ours = |f: &PathBuf| f.file_name().is_some_and(|n| name.starts_with(&*n.to_string_lossy()));
            name.ends_with(".tmp") && files.iter().any(ours)
        })
        .map(|e| e.path())
        .collect();
    files.extend(temps);
    let clip_count = clips.len();
    files.extend(clips.iter().cloned());

    let mut dirs = vec![
        keys_dir,
        DataPaths::keyframes_dir(home),
        DataPaths::replays_dir(home),
        cache_dir,
        home.join("os-integrity"),
        home.join("restore"),
        DataPaths::gate_dir(home),
    ];

    let mut kept = None;
    if keep_models {
        let models = custom_models_dir.unwrap_or_else(|| default_models_dir.clone());
        if !trim_trailing_seps(&models).eq_ignore_ascii_case(&trim_trailing_seps(&default_models_dir))
            && !is_link(&default_models_dir)
            && !has_folders(&default_models_dir)
            && let Ok(cat) = Catalog::embedded()
        {
            br_fetch::remove_from_shared_folder(&default_models_dir, &cat);
        }
        kept = models.is_dir().then_some(models);
    } else {
        if let Some(custom_models) = custom_models_dir {
            if path_is_under_prefix(&custom_models, &normalized_dir_prefix(home)) {
                dirs.push(custom_models);
            } else if out_of_reach(&custom_models) {
                folders.push(custom_models);
            } else {
                let left = Catalog::embedded()
                    .map_or(true, |cat| br_fetch::remove_from_shared_folder(&custom_models, &cat));
                log_line(
                    home,
                    &format!(
                        "uninstall: models folder outside the data folder {}",
                        if left { "kept in part or whole" } else { "cleared" }
                    ),
                );
                let is_home = trim_trailing_seps(&custom_models).eq_ignore_ascii_case(&trim_trailing_seps(home));
                if left && !is_home {
                    kept = Some(custom_models);
                }
            }
        }
        dirs.push(default_models_dir);
    }

    let mut linked_clips: Vec<PathBuf> =
        replay_folders::linked(home).iter().flat_map(|dir| replay_files(dir)).collect();
    for dir in &dirs {
        if !is_link(dir) {
            if !dir.exists() && out_of_reach(dir) {
                folders.push(dir.clone());
            }
            continue;
        }
        let target = link_target(dir);
        match fs::read_dir(&target) {
            Ok(_) if *dir == DataPaths::replays_dir(home) => linked_clips.extend(replay_files(&target)),
            Ok(_) if is_empty_dir(&target) => {}
            _ => folders.push(target),
        }
    }

    let deadline = Instant::now() + DELETE_RETRY_FOR;
    let mut left = loop {
        let mut left = Vec::new();
        for file in &files {
            let _ = fs::remove_file(file);
            leftovers(file, None, &mut left);
        }
        for dir in &dirs {
            delete_tree(dir);
            leftovers(dir, None, &mut left);
        }
        if left.is_empty() || Instant::now() >= deadline {
            break left;
        }
        std::thread::sleep(DELETE_RETRY_DELAY);
    };
    let clips_left = clips.iter().filter(|c| left.contains(c)).count();
    log_line(
        home,
        &format!(
            "uninstall: {} saved replays deleted from the replay folders, {clips_left} left; {} data items could not be deleted",
            clip_count - clips_left,
            left.len()
        ),
    );
    linked_clips.retain(|clip| clip.exists());
    left.append(&mut linked_clips);
    folders.sort();
    folders.dedup();
    exports.retain(|d| br_contracts::export_folders::has_video(d));
    exports.sort();

    let bin_dir = home.join("app").join("bin");
    if bin_dir.is_dir() {
        shims::sweep_old_files(&bin_dir, home);
        let _ = fs::remove_dir(&bin_dir);
        let _ = fs::remove_dir(home.join("app"));
    }

    Ok((kept, DataLeft { files: left, folders, exports, tpm_key: false }))
}

pub(crate) fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

pub(crate) fn link_target(link: &Path) -> PathBuf {
    match (link.parent(), fs::read_link(link)) {
        (Some(parent), Ok(target)) => parent.join(target),
        _ => link.to_path_buf(),
    }
}

fn replay_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| DataPaths::is_replay_file_name(&n.to_string_lossy()))
                && p.is_file()
        })
        .collect()
}

fn is_empty_dir(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
}

fn has_entries(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

fn has_folders(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| entries.flatten().any(|e| !e.file_type().is_ok_and(|t| t.is_file())))
}

// PRIVACY: a link is removed itself; what it points to is never touched.
fn delete_tree(path: &Path) {
    if fs::remove_dir_all(path).is_ok() {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if !meta.is_dir() {
        let _ = fs::remove_file(path).or_else(|_| fs::remove_dir(path));
        return;
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            delete_tree(&entry.path());
        }
    }
    let _ = fs::remove_dir(path);
}

fn leftovers(path: &Path, keep: Option<&Path>, out: &mut Vec<PathBuf>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    let is_kept = keep.is_some_and(|k| trim_trailing_seps(k).eq_ignore_ascii_case(&trim_trailing_seps(path)));
    let holds_kept = keep.is_some_and(|k| path_is_under_prefix(k, &normalized_dir_prefix(path)));
    if is_kept || (holds_kept && meta.file_type().is_symlink()) {
        return;
    }
    if !meta.is_dir() || !has_entries(path) {
        out.push(path.to_path_buf());
        return;
    }
    for entry in fs::read_dir(path).into_iter().flatten().flatten() {
        leftovers(&entry.path(), keep, out);
    }
}

pub fn setup_bench_requested() -> bool {
    std::env::var_os(SETUP_BENCH_ENV).is_some_and(|v| v == "1")
}

pub const SETUP_BENCH_ENV: &str = "BR_SETUP_BENCH";

fn check_speed<P: Progress + ?Sized>(ctx: &Ctx, set: ModelSet, progress: &P) -> bool {
    use crate::hwcheck::speed;
    if set == ModelSet::Lite {
        log_line(&ctx.home, "hwcheck stage 2 skipped: the Lite set has no image model");
        return false;
    }
    let whisper = set == ModelSet::Full;
    let worker = speed::worker_exe(&ctx.install_dir);
    if !worker.is_file() {
        return false;
    }
    progress.step(Step::CheckingSpeed);
    let tokens = configured_image_tokens(&ctx.home);
    let skip = || progress.stop_models_requested();
    match speed::run_bench(&worker, &ctx.home, speed::BENCH_TIMEOUT, &skip) {
        Ok(bench) => {
            match speed::evaluate_speed(&bench, tokens, whisper) {
                Some(check) => {
                    speed::save_verdict(&ctx.home, &check);
                    log_line(&ctx.home, &check.log_line());
                    progress.speed_checked(&check);
                }
                None => log_line(
                    &ctx.home,
                    &format!(
                        "hwcheck stage 2: no verdict (chosen={}, tokens={tokens})",
                        bench.chosen
                    ),
                ),
            }
            let need = speed::npu_rejects_embedder(&bench)
                && !resolve_models_dir(&ctx.home)
                    .join(br_fetch::selection::SIGLIP)
                    .join("manifest.json")
                    .is_file();
            if need {
                log_line(
                    &ctx.home,
                    "hwcheck stage 2: EmbeddingGemma 2 failed on the NPU; downloading SigLIP 2",
                );
            }
            need
        }
        Err(e) => {
            log_line(&ctx.home, &format!("hwcheck stage 2 skipped: {e}"));
            false
        }
    }
}

fn write_model_selection(home: &Path, lite: bool, catalog: Option<&Catalog>) {
    let models_dir = resolve_models_dir(home);
    let profile = probe_hardware_profile();
    let siglip = br_fetch::selection::SIGLIP;
    let siglip_present = models_dir.join(siglip).join("manifest.json").is_file();
    let owned_cat;
    let cat = match catalog {
        Some(c) => Some(c),
        None => {
            owned_cat = Catalog::embedded().ok();
            owned_cat.as_ref()
        }
    };
    let benched = cat.map(|c| benchmarked_components(home, &models_dir, c)).unwrap_or_default();
    let mut kept = Vec::new();
    match br_fetch::Selection::update(&models_dir, |sel| {
        let prior = sel.clone();
        apply_setup_selection(sel, &profile, cat, siglip_present);
        kept = keep_benchmark_choice(sel, &prior, &benched, &models_dir, cat);
        plan_filter_model(sel, &models_dir, cat, filter_model_planned(home, lite));
    }) {
        Ok(sel) => log_line(
            home,
            &format!(
                "model selection: backends {:?}, intel_npu={}, siglip={}, image filter={}",
                sel.backends
                    .as_ref()
                    .map(|b| b.iter().map(|x| x.as_str()).collect::<Vec<_>>()),
                profile.intel_npu,
                if sel.wants_component(siglip) {
                    "kept"
                } else {
                    "left out"
                },
                if sel.wants_component(br_contracts::nsfw::FILTER_COMPONENT) {
                    "kept"
                } else {
                    "left out"
                }
            ),
        ),
        Err(e) => log_line(home, &format!("model selection not written: {e}")),
    }
    if !kept.is_empty() {
        log_line(
            home,
            &format!("model selection: kept the benchmark's choice for {}", kept.join(", ")),
        );
    }
}

fn bench_kind(id: &str) -> Option<&'static str> {
    use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
    match id {
        "embeddinggemma-2" | br_fetch::catalog::LITE_EMBEDDER => Some(KIND_EMBEDDER),
        "ocr" => Some(KIND_OCR),
        "ner" => Some(KIND_NER),
        br_contracts::nsfw::FILTER_COMPONENT => Some(KIND_NSFW),
        _ if id.starts_with("whisper-") => Some(KIND_WHISPER),
        _ => None,
    }
}

pub(crate) fn benchmarked_components(
    home: &Path,
    models_dir: &Path,
    catalog: &Catalog,
) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let path = DataPaths::balance_cache(home);
    let mtime = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(bench_at) = mtime(&path) else {
        return out;
    };
    let Some(rows) = fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("rows").and_then(|r| r.as_array().cloned()))
    else {
        return out;
    };
    let kinds: std::collections::BTreeSet<String> = rows
        .iter()
        .filter_map(|r| r.get("kind").and_then(|k| k.as_str()).map(str::to_string))
        .collect();
    let comps_of = |kind: &str| {
        catalog
            .components
            .iter()
            .filter(move |c| bench_kind(&c.id) == Some(kind))
            .map(|c| c.id.clone())
            .collect::<Vec<_>>()
    };
    for kind in &kinds {
        let ids = comps_of(kind);
        let newer_install = ids.iter().any(|id| {
            mtime(&models_dir.join(id).join("manifest.json")).is_some_and(|at| at > bench_at)
        });
        if !newer_install {
            out.extend(ids);
        }
    }
    out
}

pub(crate) fn keep_benchmark_choice(
    sel: &mut br_fetch::Selection,
    prior: &br_fetch::Selection,
    benched: &std::collections::BTreeSet<String>,
    models_dir: &Path,
    catalog: Option<&Catalog>,
) -> Vec<String> {
    let installed = |id: &str| models_dir.join(id).join("manifest.json").is_file();
    let mut kept = Vec::new();
    for id in benched {
        if id == br_fetch::selection::SIGLIP {
            continue;
        }
        if prior.exclude_components.contains(id) {
            let kind = bench_kind(id);
            let sibling_installed = catalog.is_some_and(|c| {
                c.components.iter().any(|o| {
                    o.id != *id
                        && bench_kind(&o.id) == kind
                        && !prior.exclude_components.contains(&o.id)
                        && installed(&o.id)
                })
            });
            if sibling_installed {
                sel.exclude(id, None);
                kept.push(id.clone());
            }
            continue;
        }
        if let Some(files) = prior.exclude_files.get(id)
            && !files.is_empty()
            && installed(id)
        {
            let list: Vec<String> = files.iter().cloned().collect();
            sel.exclude(id, Some(&list));
            kept.push(id.clone());
        }
    }
    kept
}

pub(crate) fn probe_hardware_profile() -> br_fetch::HardwareProfile {
    let hw = crate::hwcheck::probe();
    crate::hwcheck::hardware_profile(&hw, crate::hwcheck::intel_cpu())
}

pub(crate) fn apply_setup_selection(
    sel: &mut br_fetch::Selection,
    profile: &br_fetch::HardwareProfile,
    catalog: Option<&Catalog>,
    siglip_present: bool,
) {
    sel.backends = br_fetch::Selection::for_hardware(profile).backends;
    if let Some(c) = catalog {
        for comp in &c.components {
            if comp.id != br_fetch::selection::SIGLIP {
                sel.include(c, &comp.id, None);
            }
        }
    }
    if !siglip_present {
        sel.exclude(br_fetch::selection::SIGLIP, None);
    }
}

fn filter_model_planned(home: &Path, lite: bool) -> bool {
    use br_contracts::nsfw::{LEVEL_BEFORE_080, NSFW_LEVELS, filter_model_wanted};
    let mut settings = match fs::read_to_string(DataPaths::settings_file(home)) {
        Ok(raw) => {
            let raw = strip_jsonc(&raw);
            let stored = serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v.get("privacy")?.get("nsfwLevel")?.as_str().map(str::to_string))
                .filter(|l| NSFW_LEVELS.contains(&l.as_str()));
            let mut s: Settings = serde_json::from_str(&raw).unwrap_or_default();
            s.privacy.nsfw_level = stored.unwrap_or_else(|| LEVEL_BEFORE_080.to_string());
            s
        }
        Err(_) => {
            let mut s = Settings::default();
            if DataPaths::settings_file(home).exists() || DataPaths::settings_guard_file(home).exists() {
                s.privacy.nsfw_level = LEVEL_BEFORE_080.to_string();
            }
            s
        }
    };
    let edition = if lite { Edition::Lite } else { Edition::Full };
    settings.inference.edition = edition.as_str().to_string();
    filter_model_wanted(&settings)
}

fn plan_filter_model(
    sel: &mut br_fetch::Selection,
    models_dir: &Path,
    catalog: Option<&Catalog>,
    wanted: bool,
) {
    if let Some(c) = catalog {
        sel.set_wanted_if_absent(models_dir, c, br_contracts::nsfw::FILTER_COMPONENT, wanted);
    }
}

pub(crate) fn planned_selection(
    models_dir: &Path,
    profile: &br_fetch::HardwareProfile,
    home: &Path,
    lite: bool,
    catalog: Option<&Catalog>,
) -> br_fetch::Selection {
    let siglip_present = models_dir
        .join(br_fetch::selection::SIGLIP)
        .join("manifest.json")
        .is_file();
    let owned_cat;
    let cat = match catalog {
        Some(c) => Some(c),
        None => {
            owned_cat = Catalog::embedded().ok();
            owned_cat.as_ref()
        }
    };
    let mut sel = br_fetch::Selection::load(models_dir);
    let prior = sel.clone();
    apply_setup_selection(&mut sel, profile, cat, siglip_present);
    if let Some(c) = cat {
        let benched = benchmarked_components(home, models_dir, c);
        keep_benchmark_choice(&mut sel, &prior, &benched, models_dir, cat);
        plan_filter_model(&mut sel, models_dir, cat, filter_model_planned(home, lite));
    }
    sel
}

pub fn set_download_bytes(
    cat: &Catalog,
    set: ModelSet,
    planned: Option<&br_fetch::Selection>,
) -> u64 {
    match planned {
        None => cat.bytes_for(set),
        Some(sel) => sel
            .filter(&cat.components_for(set))
            .iter()
            .fold(0u64, |a, c| a.saturating_add(c.bytes)),
    }
}

fn configured_image_tokens(home: &Path) -> i32 {
    fs::read_to_string(DataPaths::settings_file(home))
        .map(|raw| image_tokens_from_settings(&raw))
        .unwrap_or(br_contracts::IMAGE_TOKEN_FALLBACK)
}

const IMAGE_TOKEN_BUDGETS: [i32; 3] = br_contracts::IMAGE_TOKEN_BUDGETS;

pub fn image_tokens_from_settings(raw: &str) -> i32 {
    let fallback = br_contracts::IMAGE_TOKEN_FALLBACK;
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&strip_jsonc(raw)) else {
        return fallback;
    };
    value
        .get("inference")
        .and_then(|inf| inf.get("imageTokens"))
        .and_then(serde_json::Value::as_i64)
        .and_then(|t| i32::try_from(t).ok())
        .filter(|t| IMAGE_TOKEN_BUDGETS.contains(t))
        .unwrap_or(fallback)
}

fn read_settings(home: &Path) -> Option<Settings> {
    let raw = fs::read_to_string(DataPaths::settings_file(home)).ok()?;
    serde_json::from_str(&strip_jsonc(&raw)).ok()
}

fn read_custom_models_dir(home: &Path) -> Option<PathBuf> {
    Some(DataPaths::models_dir(home, &read_settings(home)?))
}

pub fn models_outside(home: &Path) -> Option<PathBuf> {
    read_custom_models_dir(home)
        .filter(|m| m.is_dir() && !path_is_under_prefix(m, &normalized_dir_prefix(home)))
}

fn trim_trailing_seps(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string()
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let pa = ParsedVersion::parse(a);
    let pb = ParsedVersion::parse(b);
    pa.cmp(&pb)
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedVersion {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Option<String>,
}

impl ParsedVersion {
    fn parse(raw: &str) -> Self {
        let without_build = raw.trim().split('+').next().unwrap_or("");
        let (core, prerelease) = match without_build.split_once('-') {
            Some((c, pre)) => (c, Some(pre.to_string())),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        Self {
            major,
            minor,
            patch,
            prerelease,
        }
    }
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for ParsedVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

pub fn copy_stub_exe(exe: &Path, len: u64, install_dir: &Path) -> Result<(), InstallError> {
    let tmp_path = install_dir.join(format!("{SETUP_EXE}.tmp"));
    let final_path = install_dir.join(SETUP_EXE);

    let copy_res = (|| -> Result<(), InstallError> {
        let mut src = File::open(exe)
            .map_err(|e| InstallError::io(format!("opening {}", exe.display()), e))?;
        let mut dst = File::create(&tmp_path)
            .map_err(|e| InstallError::io(format!("creating {}", tmp_path.display()), e))?;
        let mut limited = Read::by_ref(&mut src).take(len);
        let copied = io::copy(&mut limited, &mut dst)
            .map_err(|e| InstallError::io("copying installer stub", e))?;
        if copied != len {
            return Err(InstallError::Payload(format!(
                "short read copying installer stub ({copied} of {len} bytes)"
            )));
        }
        if let Some(fixups) = unsigned_stub_header_fixups(&mut src)? {
            if fixups
                .checksum_offset
                .checked_add(4)
                .is_none_or(|end| end > len)
                || fixups
                    .security_dir_offset
                    .checked_add(8)
                    .is_none_or(|end| end > len)
            {
                return Err(InstallError::Payload(
                    "PE header fixup offsets exceed stub length".to_string(),
                ));
            }
            dst.seek(SeekFrom::Start(fixups.checksum_offset))
                .map_err(|e| InstallError::io("seeking to stub PE CheckSum", e))?;
            dst.write_all(&[0u8; 4])
                .map_err(|e| InstallError::io("zeroing stub PE CheckSum", e))?;
            dst.seek(SeekFrom::Start(fixups.security_dir_offset))
                .map_err(|e| InstallError::io("seeking to stub PE security directory", e))?;
            dst.write_all(&[0u8; 8])
                .map_err(|e| InstallError::io("zeroing stub PE security directory", e))?;
        }
        dst.flush()
            .map_err(|e| InstallError::io("flushing installer stub", e))?;
        Ok(())
    })();

    if let Err(e) = copy_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    if let Err(e) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(InstallError::io(
            format!("renaming stub into {}", final_path.display()),
            e,
        ));
    }
    Ok(())
}

pub fn schedule_old_folder_cleanup(ctx: &Ctx, old_dir: &Path) -> bool {
    let mut dirs_postorder = Vec::new();
    let all_scheduled = collect_and_delete(ctx, old_dir, &mut dirs_postorder);
    let mut dirs_scheduled = true;
    for d in dirs_postorder {
        if fs::remove_dir(&d).is_err() && !schedule_delete_on_reboot(ctx, &d) {
            dirs_scheduled = false;
        }
    }
    if !old_dir.exists() {
        return false;
    }
    if all_scheduled && dirs_scheduled {
        return true;
    }
    let old_name = old_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| n.starts_with(crate::swap::OLD_PREFIX) && old_dir.parent() == ctx.install_dir.parent());
    if let Some(name) = old_name {
        let cmd = format!("cmd.exe /d /c rmdir /s /q \"{}\"", old_dir.display());
        match registry::write_run_once_cleanup(ctx, name, &cmd) {
            Ok(()) => {
                log_line(
                    &ctx.home,
                    &format!(
                        "cleanup: scheduled RunOnce cleanup for {}",
                        old_dir.display()
                    ),
                );
                return true;
            }
            Err(e) => {
                log_line(
                    &ctx.home,
                    &format!("cleanup: failed to write RunOnce cleanup: {e}"),
                );
            }
        }
    }
    log_line(
        &ctx.home,
        &format!(
            "cleanup: folder {} left behind (could not schedule cleanup)",
            old_dir.display()
        ),
    );
    false
}

fn schedule_or_delete_tree(ctx: &Ctx, dir: &Path) -> bool {
    let mut dirs_postorder = Vec::new();
    let mut scheduled = collect_and_delete(ctx, dir, &mut dirs_postorder);
    for d in dirs_postorder {
        if fs::remove_dir(&d).is_err() {
            scheduled &= schedule_delete_on_reboot(ctx, &d);
        }
    }
    scheduled && dir.exists()
}

fn collect_and_delete(ctx: &Ctx, dir: &Path, dirs_postorder: &mut Vec<PathBuf>) -> bool {
    let mut all_ok = true;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if !collect_and_delete(ctx, &path, dirs_postorder) {
                    all_ok = false;
                }
            } else if fs::remove_file(&path).is_err() && !schedule_delete_on_reboot(ctx, &path) {
                all_ok = false;
            }
        }
    }
    dirs_postorder.push(dir.to_path_buf());
    all_ok
}

fn schedule_delete_on_reboot(ctx: &Ctx, path: &Path) -> bool {
    if !ctx.reg_prefix.is_empty() {
        return false;
    }
    let wide = to_wide_nul(path);
    // SAFETY: wide is a NUL-terminated UTF-16 path alive across the call and destination is null for delete-on-reboot.
    let res = unsafe { MoveFileExW(PCWSTR(wide.as_ptr()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
    if let Err(e) = res {
        log_line(
            &ctx.home,
            &format!(
                "MoveFileExW(DELAY_UNTIL_REBOOT) failed for {}: {e}",
                path.display()
            ),
        );
        false
    } else {
        true
    }
}

// LOCK: single-instance SetupLock prevents two installers from modifying the same data folder at once.
pub(crate) fn acquire_setup_lock(home: &Path) -> Result<OwnedMutex, InstallError> {
    acquire_named_mutex(home, &PipeNames::setup_lock_for(home), "setup lock", false)
}

pub(crate) fn acquire_setup_mutex(home: &Path) -> Result<OwnedMutex, InstallError> {
    let mutex = acquire_named_mutex(home, &PipeNames::setup_mutex_for(home), "setup mutex", true)?;
    record_hook(TestHookEvent::AcquireSetupMutex);
    Ok(mutex)
}

fn acquire_named_mutex(home: &Path, name: &str, what: &str, is_setup_mutex: bool) -> Result<OwnedMutex, InstallError> {
    let wide = to_wide_nul(name);
    // SAFETY: wide is a NUL-terminated UTF-16 mutex name alive across the call.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }.map_err(|e| {
        InstallError::io(
            format!("creating {what} '{name}'"),
            io::Error::from_raw_os_error(e.code().0),
        )
    })?;
    // SAFETY: GetLastError reads thread-local Win32 error state set by CreateMutexW immediately above.
    let last = unsafe { GetLastError() };
    if last == ERROR_ALREADY_EXISTS {
        // SAFETY: handle is an owned mutex handle from CreateMutexW above and is not used after closing.
        unsafe {
            let _ = CloseHandle(handle);
        }
        log_line(home, "setup already running (mutex held)");
        return Err(InstallError::AlreadyRunning);
    }
    Ok(OwnedMutex { handle, is_setup_mutex })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct LastInstallReport<'a> {
    version: &'a str,
    exit_code: i32,
    utc: String,
}

pub fn report_last_install(home: &Path, version: &str, exit_code: i32) {
    let report = LastInstallReport {
        version,
        exit_code,
        utc: crate::log::utc_now(),
    };
    if let Ok(json) = serde_json::to_vec(&report) {
        let _ = atomic_file::write_unsynced(&DataPaths::updates_dir(home).join("last-install.json"), &json);
    }
}

pub(crate) struct OwnedMutex {
    handle: HANDLE,
    is_setup_mutex: bool,
}

impl Drop for OwnedMutex {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: self.handle is an owned mutex handle from CreateMutexW, checked non-invalid above and closed once on drop.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
        if self.is_setup_mutex {
            record_hook(TestHookEvent::ReleaseSetupMutex);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::{SETUP_JSON, SetupManifest, append_payload};

    #[test]
    fn the_shown_model_size_counts_versions_that_were_left_out_before() {
        let _why = br_testwhy::why!("sweep 24 D1: Setup said 1.1 GB and downloaded 1.62 GB, because a model with one version on disk counted as complete although the new choice also wants the versions left out earlier; the size is counted per file with the new choice");
        let base = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
        let models = &base.join(format!("br-model-size-{}", std::process::id()));
        let _ = fs::remove_dir_all(models);
        let file = |path: &str, size: u64, sha: &str| br_fetch::CatalogFile {
            path: path.into(),
            size,
            sha256: sha.into(),
            backend: None,
        };
        let comp = br_fetch::Component {
            id: "embed".into(),
            sets: vec!["full".into()],
            bytes: 111,
            files: vec![
                file("manifest.json", 1, "62c66a7a5dd70c3146618063c344e531e6d4b59e379808443ce962b3abd63c5a"),
                file("text.fp16.onnx", 10, ""),
                file("text.int8.onnx", 100, ""),
            ],
        };
        let cat = Catalog { repo: String::new(), revision: String::new(), base_url: String::new(), components: vec![comp] };
        fs::create_dir_all(models.join("embed")).unwrap();
        fs::write(models.join("embed/manifest.json"), "m").unwrap();
        fs::write(models.join("embed/text.fp16.onnx"), [0u8; 10]).unwrap();
        let mut kept = br_fetch::Selection::default();
        kept.exclude("embed", Some(&["text.int8.onnx".to_string()]));
        assert_eq!(0, remaining_model_bytes(models, &cat, ModelSet::Full, &kept));
        assert_eq!(100, remaining_model_bytes(models, &cat, ModelSet::Full, &br_fetch::Selection::default()));
        fs::remove_dir_all(models).unwrap();
    }

    #[test]
    fn setup_plans_the_filter_model_only_where_the_level_uses_it() {
        let _why = br_testwhy::why!("D-58, D-59 b, D-63 (0.8.0): a new Full install downloads no filter model; Lite, an older install and a text index still get it");
        let base = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
        let home = &base.join(format!("br-filter-plan-{}", std::process::id()));
        let _ = fs::remove_dir_all(home);
        assert!(!filter_model_planned(home, false));
        assert!(filter_model_planned(home, true));
        let stored = |json: &str| {
            let file = DataPaths::settings_file(home);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, json).unwrap();
            (filter_model_planned(home, false), filter_model_planned(home, true))
        };
        assert_eq!((true, true), stored("{}"), "an older install without the key keeps the strongest level");
        assert_eq!((true, true), stored(r#"{"privacy":{"nsfwLevel":"balanced"}}"#));
        assert_eq!((false, true), stored(r#"{"privacy":{"nsfwLevel":"fast"}}"#));
        assert_eq!((true, true), stored(r#"{"privacy":{"nsfwLevel":"fast"},"inference":{"embeddingModel":"text"}}"#));
        assert_eq!((false, false), stored(r#"{"privacy":{"nsfwFilter":false,"nsfwLevel":"strongest"}}"#));
        assert_eq!((true, true), stored("not json"));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn setup_selection_brings_back_every_pruned_variant_but_not_siglip() {
        let _why = br_testwhy::why!("6d3b2ed: Setup clears prior OCR and NSFW file exclusions so benchmarks test all variants while keeping SigLIP 2 excluded (agents.md 3.9)");
        let mut sel = br_fetch::Selection::default();
        sel.exclude("ocr", Some(&["rec-br.fp16.onnx".to_string(), "rec-br-lite.onnx".to_string()]));
        sel.exclude("nsfw-filter", Some(&["model.fp32.onnx".to_string()]));
        let profile = br_fetch::HardwareProfile::default();
        let cat = Catalog::embedded().unwrap();
        apply_setup_selection(&mut sel, &profile, Some(&cat), false);
        assert!(!sel.exclude_files.contains_key("ocr"));
        assert!(!sel.exclude_files.contains_key("nsfw-filter"), "every precision comes back for the benchmark");
        assert!(sel.wants_component("ocr"));
        assert!(!sel.wants_component(br_fetch::selection::SIGLIP), "SigLIP only after the user agrees");
    }
    use zip::CompressionMethod;
    use zip::write::{SimpleFileOptions, ZipWriter};

    #[test]
    fn image_tokens_read_leniently_like_the_worker_c5() {
        let _why = br_testwhy::why!("8d46ade (C5): wrong-typed key in settings.json reset imageTokens to 140 causing false weak-PC notes; parse JSONC leniently like worker");
        let raw = r#"{"capture": {"intervalMs": "2000"}, "inference": {"imageTokens": 280}}"#;
        assert_eq!(image_tokens_from_settings(raw), 280);
        assert_eq!(image_tokens_from_settings(r#"{"inference": {"imageTokens": 70}}"#), 70);
        assert_eq!(image_tokens_from_settings(r#"{"inference": {"imageTokens": 0}}"#), 140);
        assert_eq!(image_tokens_from_settings(r#"{"inference": {"imageTokens": 99}}"#), 140);
        assert_eq!(image_tokens_from_settings(r#"{"inference": {"imageTokens": "x"}}"#), 140);
        assert_eq!(image_tokens_from_settings("not json"), 140);
        assert_eq!(
            image_tokens_from_settings("{\n // c\n \"inference\": {\"imageTokens\": 280,},\n}"),
            280
        );
    }

    #[test]
    fn separate_volume_models_dir_checks_each_volume_s7_8() {
        let _why = br_testwhy::why!("bddd1bf (S7-8): model free space was checked against the install volume instead of a separate models volume; check each volume separately");
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"K:\scratch\br-rust\test-tmp"));
        let root = base.join(format!("s7-8-vol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());

        let ctx = Ctx::for_test(&root, &format!(r"Software\BetterRecallTests\s7-8-{}", std::process::id()));
        let stub = root.join("stub.exe");
        let zip_path = root.join("payload.zip");
        let exe = root.join("setup.exe");
        fs::write(&stub, b"MZ-STUB").unwrap();
        {
            let file = File::create(&zip_path).unwrap();
            let mut w = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            let manifest = SetupManifest {
                version: "0.3.0-dev".to_string(),
                files: 1,
                bytes: 100,
            };
            w.start_file(SETUP_JSON, opts).unwrap();
            w.write_all(serde_json::to_string(&manifest).unwrap().as_bytes())
                .unwrap();
            w.start_file(InstallLayout::AGENT_EXE, opts).unwrap();
            w.write_all(&[b'A'; 100]).unwrap();
            w.finish().unwrap();
        }
        let trailer = append_payload(&stub, &zip_path, &exe).unwrap();

        let other_drive = ['Z', 'Y', 'X', 'W', 'Q']
            .into_iter()
            .map(|d| PathBuf::from(format!("{d}:\\nonexistent-s7-8\\models")))
            .find(|p| !Path::new(&format!("{}:\\", p.to_string_lossy().chars().next().unwrap())).exists())
            .expect("find unused drive letter");

        let err = extract_to_staging_with_progress_and_spaces(
            &ctx,
            &exe,
            &trailer,
            100_000,
            Some(&other_drive),
            |_| Ok(2000),
            |_| Ok(50_000),
            &NoProgress,
        )
        .expect_err("insufficient space on model volume must fail");
        assert!(matches!(
            err,
            InstallError::NotEnoughSpace {
                needed: 100_000,
                available: 50_000
            }
        ));

        let staged = extract_to_staging_with_progress_and_spaces(
            &ctx,
            &exe,
            &trailer,
            100_000,
            Some(&other_drive),
            |_| Ok(2000),
            |_| Ok(200_000),
            &NoProgress,
        )
        .expect("sufficient space on each separate volume must succeed");
        let _ = fs::remove_dir_all(&staged.dir);
    }
}
