// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Top-level install, uninstall, and modify orchestration.

use std::cmp::Ordering;
use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use br_contracts::{DataPaths, Edition, InstallLayout, PipeNames, Settings, full_path, strip_jsonc};
use br_fetch::{
    Catalog, ComponentState, FetchError, FetchProgress, InstallOptions, ModelSet,
    install_components, remove_components_from_catalog,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Profile, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::{GUID, PCWSTR};

use crate::InstallError;
use crate::ctx::Ctx;
use crate::edition::{installed_edition, model_set_for};
use crate::extract::{
    available_disk_space, extract_to_staging_with_progress_and_spaces, read_install_marker,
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
use crate::swap::{old_folder_path, rename_with_retry, swap_into_place};

/// Installed filename of the payload-stripped setup binary.
pub const SETUP_EXE: &str = "BetterRecall-Setup.exe";

/// Base single-instance mutex name (scoped via `PipeNames::scoped` for non-default homes).
pub const SETUP_MUTEX: &str = PipeNames::SETUP_MUTEX;
/// Base single-instance setup lock name (B1: installer-vs-installer exclusion).
pub const SETUP_LOCK: &str = PipeNames::SETUP_LOCK;

/// Which AI models the user chose to install (recorded in HKCU; downloaded in I3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelMode {
    Full,
    Minimal,
    #[default]
    Later,
}

impl ModelMode {
    /// Canonical lowercase registry and CLI representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Minimal => "minimal",
            Self::Later => "later",
        }
    }

    /// Parses a case-insensitive model mode string (`full`, `minimal`, `later`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "minimal" => Some(Self::Minimal),
            "later" => Some(Self::Later),
            _ => None,
        }
    }

    /// Maps `Full`/`Minimal` to the corresponding [`ModelSet`]; returns `None` for `Later`.
    pub fn to_model_set(self) -> Option<ModelSet> {
        match self {
            Self::Full => Some(ModelSet::Full),
            Self::Minimal => Some(ModelSet::Minimal),
            Self::Later => None,
        }
    }
}

/// Outcome of the model download step during install or modify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelsResult {
    Complete,
    Skipped,
    Cancelled,
    Offline,
    Failed(String),
}

/// Options for [`install`].
#[derive(Debug, Clone, Default)]
pub struct InstallOpts {
    pub allow_downgrade: bool,
    pub model_mode: ModelMode,
    /// When true, records `model_mode` in the registry without downloading or removing models
    /// (used by silent upgrades when `/models=` was not passed).
    pub skip_model_download: bool,
    /// Edition to install (plan 0.4.2 item 9), written as HKCU `SetupEdition`; `None` keeps the
    /// installed one (upgrades without `/edition=`).
    pub edition: Option<Edition>,
    /// Optional catalog override for tests; production always leaves this `None` (uses embedded).
    pub catalog: Option<Catalog>,
    /// Optional v1 trust root override for tests; `None` uses the compile-time embedded trust root (or skips).
    pub trust_root: Option<br_integrity::TrustRoot>,
}

/// Options for [`modify_with_progress`].
#[derive(Debug, Clone, Default)]
pub struct ModifyOpts {
    pub model_mode: ModelMode,
    /// Optional catalog override for tests; production always leaves this `None` (uses embedded).
    pub catalog: Option<Catalog>,
    /// Optional v1 trust root override for tests; `None` uses the compile-time embedded trust root (or skips).
    pub trust_root: Option<br_integrity::TrustRoot>,
}

/// Options for [`uninstall`].
#[derive(Debug, Clone, Default)]
pub struct UninstallOpts {
    pub delete_data: bool,
    /// With `delete_data`: the models folder stays (everything else in the data folder goes).
    pub keep_models: bool,
    /// Optional v1 trust root override for tests; `None` uses the compile-time embedded trust root (or skips).
    pub trust_root: Option<br_integrity::TrustRoot>,
}

/// Result of an install, uninstall, or modify action.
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
        /// N2: `Some(home)` when `delete_data` was requested and `home` still exists afterwards
        /// (e.g. unknown files remained inside it). Kept models alone do not count.
        data_folder_kept: Option<PathBuf>,
        /// `keep_models`: the models folder that stayed. With "Keep my data and models": a
        /// custom models folder outside the data folder (it stays too).
        models_kept: Option<PathBuf>,
        /// "Keep my data and models": the data folder that stayed (sweep 12 V38).
        data_kept: Option<PathBuf>,
    },
    NothingToDo,
    /// Uninstall handed over to a temp copy of the setup exe (see `cli`).
    Relaunched,
}

/// Recorded installer lifecycle events for integration tests (C1, F1).
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestHookEvent {
    AcquireSetupMutex,
    ReleaseSetupMutex,
    CloseRunning,
    StartAgent,
    DownloadModels,
}

struct TestHookState {
    events: Vec<TestHookEvent>,
    stub_start_agent: bool,
}

thread_local! {
    static TEST_HOOKS: std::cell::RefCell<Option<TestHookState>> =
        const { std::cell::RefCell::new(None) };
}

/// RAII guard enabling thread-local event recording (and optional `start_agent` stubbing)
/// for integration tests (C1, F1).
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
            });
        });
        Self { _private: () }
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
    close_running_report(ctx)
}

/// Sweep 9 E5: closes the running app so a model file it holds can be replaced. Only when this
/// run may start it again (`may_close`); records in `early` whether its window was open.
fn free_model_files(
    ctx: &Ctx,
    progress: &dyn Progress,
    may_close: bool,
    early: &std::cell::Cell<Option<bool>>,
) -> bool {
    if !may_close || !ctx.start_after {
        return false;
    }
    progress.step(Step::Closing);
    let closed = acquire_setup_mutex(&ctx.home).and_then(|_mutex| close_running_hooked_report(ctx));
    match closed {
        Ok(c) => {
            // Nothing of ours was running: the file is held by something else.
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

/// Resolves the models directory for `home`, honoring `settings.json` when present.
pub fn resolve_models_dir(home: &Path) -> PathBuf {
    read_custom_models_dir(home)
        .unwrap_or_else(|| DataPaths::models_dir(home, &Settings::default()))
}

/// Sweep 13 N11: bytes still to fetch for `set`, counted through `planned` (the selection Setup
/// is about to write, see [`planned_selection`]): a missing component counts only the files
/// this PC downloads, not every backend's graphs.
fn remaining_model_bytes(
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
                ComponentState::Complete => 0,
                ComponentState::Missing => planned.filter(&[c]).first().map_or(0, |f| f.bytes),
                ComponentState::Partial => remaining_bytes_for_component(models_dir, c),
            }
        })
        .fold(0u64, u64::saturating_add)
}

fn remaining_bytes_for_component(models_dir: &Path, comp: &br_fetch::Component) -> u64 {
    // Sweep 9 E3: shared with the agent's Models page sizes (`br_fetch::remaining_bytes`).
    br_fetch::remaining_bytes(models_dir, comp, true)
}

/// C2: Full-only components (catalog set `full` minus `minimal`) that have a complete install
/// on disk (`manifest.json` present).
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

/// C2: Full-only components (catalog set `full` minus `minimal`) whose folder exists on disk.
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

/// Sweep 9 E2: the stored `ModelMode` (the user's own choice) wins. Only without one (an install
/// from before the value existed) is the mode read from disk: `Full` when every Full-only
/// component is complete. A single Full-only model added on the Models page no longer turns
/// the next upgrade or Modify into "Full".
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

/// Sweep 9 E2: the Full-only components a Modify to Minimal removes. Only models Setup put there
/// (stored mode `Full`, or no stored mode on an old install) go; Full-only models the user added
/// on the Models page under a Minimal or Later choice stay.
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

/// Effective current model mode: the stored `ModelMode`, else the mode read from disk (see
/// [`detect_existing_model_mode`]), else `Later`.
pub fn effective_model_mode(ctx: &Ctx, catalog: Option<&Catalog>) -> ModelMode {
    detect_existing_model_mode(ctx, catalog).unwrap_or(ModelMode::Later)
}

/// Runs the full installation flow.
pub fn install(ctx: &Ctx, exe: &Path, opts: &InstallOpts) -> Result<Outcome, InstallError> {
    install_with_progress(ctx, exe, opts, available_disk_space, &NoProgress)
}

/// Same as [`install`], with an injectable free-space source for tests.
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

/// Same as [`install_with_space`], with progress reporting and cooperative cancellation.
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
    // B1 / C1: take SETUP_LOCK for installer-vs-installer exclusion; SETUP_MUTEX is taken
    // only right before closing the running app so refused runs never signal an update.
    // Sweep 8 S7-14: hold _lock across report_last_install and skip reporting AlreadyRunning
    // so a refused concurrent instance never clobbers the active installer's report.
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
            // N1: log every non-zero install result with exit code and error Display before report_last_install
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
    // C1: report the result to the agent at the end of every install/upgrade run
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
    // Plan 0.4.2 item 9: the edition decides the model set (Lite takes the Lite set).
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

    // The payload hash is checked once, by `extract_to_staging_with_progress`, before anything is
    // extracted; the version read here only decides whether to refuse a downgrade.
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
    let version = staged.manifest.version.clone();

    // Sweep 8 S7-2: the stub goes into the staging folder and the whole folder, stub included, is
    // checked before anything is closed or swapped. A failed copy or check now leaves the old
    // install untouched (it used to run after the swap had already deleted the old folder).
    if let Err(e) = copy_stub_exe(exe, stub_len(&trailer), &staged.dir) {
        let _ = fs::remove_dir_all(&staged.dir);
        log_line(&ctx.home, &format!("install: copying {SETUP_EXE} failed: {e}"));
        return Err(e);
    }
    let trust_root = resolve_trust_root(opts.trust_root.as_ref());
    let mut verified_payload_trust: Option<br_integrity::VerifiedTrust> = None;
    if let Some(ref v1) = trust_root {
        let now = std::time::SystemTime::now();
        // Newest of: embedded v1, trust already stored on this PC, trust shipped in the payload
        // (each chain-verified from v1), so an older payload cannot undo a revocation.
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

    // Sweep 9 E2: store the mode the user chose. "Install models later" changes no models, so
    // on an upgrade it keeps the stored choice instead of overwriting it.
    let effective_mode_after = match (opts.model_mode, registry::read_model_mode(ctx)) {
        (ModelMode::Later, Some(stored)) => stored,
        (chosen, _) => chosen,
    };

    let agent_started = {
        // C1: take SETUP_MUTEX only right before closing the running app and release it once
        // the swap, registration, relay copy and (when start_after) agent start are done.
        let _mutex = acquire_setup_mutex(&ctx.home)?;

        progress.step(Step::Closing);
        let agent_was_running = close_running_hooked(ctx)?;
        // N2: any failure or cancel from here on restarts the agent that was running, so a
        // refused upgrade (folder in use, exit 3) does not leave BetterRecall stopped.
        let mut restart_on_exit = RestartAgentGuard {
            ctx,
            armed: agent_was_running,
            op: "install",
        };

        // Checkpoint 5 C1: the worker owns the point of no return. A Cancel that arrives after
        // this commit (during launcher cleanup or the swap) is ignored instead of silently
        // turning into a stopped model download.
        if !progress.commit() {
            let _ = fs::remove_dir_all(&staged.dir);
            log_line(&ctx.home, "install cancelled before swap");
            return Err(InstallError::Cancelled);
        }

        shims::cleanup_launcher_installs(&ctx.home);

        progress.step(Step::Swapping);
        swap_into_place(ctx, staged)?;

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
        if let Some(e) = opts.edition {
            registry::write_setup_edition(ctx, e)?;
        }
        shortcut::create_shortcut(ctx)?;

        restart_on_exit.armed = false;
        if ctx.start_after {
            start_agent(ctx)?;
            true
        } else {
            false
        }
    };

    // 0.4.3: which model files belong on this PC, for this download and every later one.
    let sel_cat = model_plan
        .as_ref()
        .map(|(cat, _)| cat)
        .or(opts.catalog.as_ref());
    write_model_selection(&ctx.home, edition == Edition::Lite, sel_cat);

    // C1: model download runs after the new agent was started, with SETUP_MUTEX released.
    let models = if let Some((ref cat, set)) = model_plan {
        progress.step(Step::DownloadingModels);
        let early = std::cell::Cell::new(None::<bool>);
        let free_files = || free_model_files(ctx, progress, agent_started, &early);
        let (result, mut downloaded_files) =
            download_models_set(&ctx.home, cat, set, progress, &free_files);
        // Sweep 9 E5: the app was closed for a file replacement; start it again below.
        if early.get().is_some() {
            downloaded_files = downloaded_files.max(1);
        }
        // C1: if any component was downloaded and the agent was started by this run, restart it
        // (holding SETUP_MUTEX only around close + start) so the worker loads the new models.
        // Checkpoint 5b C4: also after a Stop or failure that left newly completed components.
        // 0.4.1 hardware check stage 2 runs only after a complete fresh download, with the agent
        // (and its worker) closed so nothing else uses the device while it is measured.
        let measure = downloaded_files > 0 && result == ModelsResult::Complete;
        if downloaded_files > 0 && agent_started {
            // Checkpoint 5 X1: leave DownloadingModels so "Stop download" no longer applies.
            progress.step(Step::Closing);
            let _mutex = acquire_setup_mutex(&ctx.home)?;
            let closed = close_running_hooked_report(ctx)?;
            if measure && check_speed(ctx, set, progress) {
                fetch_siglip_after_stage2(&ctx.home, cat, progress);
            }
            start_agent(ctx)?;
            // Sweep 9 E4: the user opened BetterRecall while the models downloaded; bring the
            // window back instead of leaving only the (tray) agent running.
            if closed.ui_visible || early.get() == Some(true) {
                start_ui(ctx);
            }
        } else if measure && check_speed(ctx, set, progress) {
            fetch_siglip_after_stage2(&ctx.home, cat, progress);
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

/// Restarts the agent from the install folder when an install that closed it does not finish.
struct RestartAgentGuard<'a> {
    ctx: &'a Ctx,
    armed: bool,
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
        }
    }
}

/// Uninstalls BetterRecall from `ctx.install_dir`, optionally deleting allowlisted data in `ctx.home`.
pub fn uninstall(ctx: &Ctx, opts: &UninstallOpts) -> Result<Outcome, InstallError> {
    uninstall_with_progress(ctx, opts, &NoProgress)
}

/// Same as [`uninstall`], with progress reporting.
pub fn uninstall_with_progress(
    ctx: &Ctx,
    opts: &UninstallOpts,
    progress: &dyn Progress,
) -> Result<Outcome, InstallError> {
    if opts.delete_data {
        validate_delete_data_home(&ctx.home)?;
    }
    let outcome = uninstall_with_progress_inner(ctx, opts, progress);
    if let Err(ref e) = outcome {
        // N1: log every non-zero uninstall result with exit code and error Display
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
    // B1 / C1: take SETUP_LOCK for installer-vs-installer exclusion; SETUP_MUTEX is taken
    // only from closing the app to the end (after the integrity hash).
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

    // F4: check cancel before every step up to the point of no return.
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

    // C1: take SETUP_MUTEX from closing the app to the end.
    let _mutex = acquire_setup_mutex(&ctx.home)?;

    progress.step(Step::Closing);
    let agent_was_running = close_running_hooked(ctx)?;
    // C3 / F4: restart agent if cancelled before removal or if rename fails.
    let mut restart_on_exit = RestartAgentGuard {
        ctx,
        armed: agent_was_running,
        op: "uninstall",
    };

    // Sweep 8 S7-3 (recheck): past this point Cancel is refused (commit), so the page does not
    // say "Cancelling..." while the removal runs to its end.
    if progress.cancelled() || !progress.commit() {
        log_line(&ctx.home, "uninstall cancelled before removing files");
        return Err(InstallError::Cancelled);
    }

    progress.step(Step::RemovingFiles);
    let mut reboot_required = false;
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
            schedule_or_delete_tree(ctx, &ctx.install_dir);
            reboot_required = ctx.install_dir.exists();
            restart_on_exit.armed = false;
            progress.step(Step::Unregistering);
            registry::unregister(ctx)?;
            shortcut::remove_shortcut(ctx)?;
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
            // Folder moved aside successfully (point of no return): disarm agent restart.
            restart_on_exit.armed = false;

            // C3: unregister and remove shortcut AFTER rename succeeds
            progress.step(Step::Unregistering);
            registry::unregister(ctx)?;
            shortcut::remove_shortcut(ctx)?;

            if let Err(e) = fs::remove_dir_all(&old_dir) {
                log_line(
                    &ctx.home,
                    &format!(
                        "uninstall: remove_dir_all failed on {}: {e}; scheduling on reboot",
                        old_dir.display()
                    ),
                );
                // F4: schedule cleanup with RunOnce fallback
                reboot_required = schedule_old_folder_cleanup(ctx, &old_dir);
            }
        }
    } else {
        if progress.cancelled() {
            log_line(&ctx.home, "uninstall cancelled before unregistering");
            return Err(InstallError::Cancelled);
        }
        restart_on_exit.armed = false;
        progress.step(Step::Unregistering);
        registry::unregister(ctx)?;
        shortcut::remove_shortcut(ctx)?;
    }

    shims::remove_relay_and_shim(ctx);
    // Sweep 9 C4 (fixer G2): drop AI client entries that point at the relay just removed.
    // Test and dev-root runs use a fake client profile (`Ctx::mcp_client_env`).
    shims::remove_client_entries(ctx);

    // Remove the machine-level Developer Mode registry flag if present (ignoring any error).
    if ctx.reg_prefix.is_empty() {
        let _ = br_contracts::developer::delete_machine_flag();
    }

    // 0.4.3: what Windows recorded about the executables (display names, compatibility
    // assistant, app-switch counters, tray icon state).
    if let Some(lad) = known_folder(&FOLDERID_LocalAppData) {
        let n = registry::remove_shell_traces(ctx, &lad);
        log_line(
            &ctx.home,
            &format!("uninstall: {n} shell trace entries removed"),
        );
    }

    let mut models_kept = None;
    let mut data_kept = None;
    if !opts.delete_data && ctx.home.exists() {
        data_kept = Some(ctx.home.clone());
        models_kept =
            read_custom_models_dir(&ctx.home).filter(|m| !m.starts_with(&ctx.home) && m.exists());
    }
    if opts.delete_data {
        progress.step(Step::DeletingData);
        models_kept = delete_home_data(&ctx.home, opts.keep_models)?;
        // The wrapping key lives in the TPM, outside the folder. Production only: test runs
        // (registry prefix set) never touch the machine's TPM.
        if ctx.reg_prefix.is_empty() {
            match crate::tpm::delete_key_for(&ctx.home) {
                Ok(found) => log_line(&ctx.home, &format!("uninstall: TPM key removed={found}")),
                Err(hr) => log_line(
                    &ctx.home,
                    &format!("uninstall: TPM key not removed (0x{hr:08X})"),
                ),
            }
        }
    }

    log_line(
        &ctx.home,
        &format!(
            "uninstall complete (reboot_required={reboot_required}, delete_data={}, keep_models={})",
            opts.delete_data, opts.keep_models
        ),
    );

    let data_folder_kept = if opts.delete_data {
        if DataPaths::is_default_home(&ctx.home) {
            // The default data folder is BetterRecall's own: what the list above did not name
            // goes too (logs included, after the last line), except the kept models.
            let _ = sweep_home(&ctx.home, models_kept.as_deref());
        } else {
            // Remove logs\ after the final log line is written; ignore failure.
            let _ = fs::remove_dir_all(DataPaths::logs_dir(&ctx.home));
            // Remove ctx.home only if it is now empty (leaves app\ or unknown files intact).
            let _ = fs::remove_dir(&ctx.home);
        }
        // N2: report when the data folder still holds more than the kept models.
        home_has_other_than(&ctx.home, models_kept.as_deref()).then(|| ctx.home.clone())
    } else {
        None
    };

    progress.step(Step::Done);
    Ok(Outcome::Uninstalled {
        reboot_required,
        data_folder_kept,
        models_kept,
        data_kept,
    })
}

/// Delete-data on the default data folder: removes everything in `home` except `keep` (the kept
/// models folder, which may sit deeper inside `home`). `keep` None removes `home` itself.
pub fn sweep_home(home: &Path, keep: Option<&Path>) -> io::Result<()> {
    let Some(keep) = keep.filter(|k| path_is_under_prefix(k, &normalized_dir_prefix(home))) else {
        return match fs::remove_dir_all(home) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    let keep_s = trim_trailing_seps(keep);
    for entry in fs::read_dir(home)? {
        let path = entry?.path();
        let p = trim_trailing_seps(&path);
        if p.eq_ignore_ascii_case(&keep_s) {
            continue;
        }
        if path.is_dir() && path_is_under_prefix(keep, &normalized_dir_prefix(&path)) {
            sweep_home(&path, Some(keep))?;
        } else if path.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// `home` exists and holds something besides `keep` (and the folders leading to it).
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

/// Updates the chosen [`ModelMode`] in the registry and downloads or removes model components.
pub fn modify_with_progress(
    ctx: &Ctx,
    opts: &ModifyOpts,
    progress: &dyn Progress,
) -> Result<Outcome, InstallError> {
    let outcome = modify_with_progress_inner(ctx, opts, progress);
    if let Err(ref e) = outcome {
        // N1: log every non-zero modify result with exit code and error Display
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
    // B1: take SETUP_LOCK for installer-vs-installer exclusion (NOT SETUP_MUTEX)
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

    // Checkpoint 5 X2: point of no return for Modify (see install).
    if !progress.commit() {
        log_line(&ctx.home, "modify cancelled before saving settings");
        return Err(InstallError::Cancelled);
    }

    progress.step(Step::SavingSettings);
    registry::write_model_mode(ctx, opts.model_mode)?;
    if ctx.install_dir.is_dir() {
        shims::place_relay_and_shim(ctx)?;
        verify_relay_copy(ctx, verified_install_trust.as_ref());
    }

    // Plan 0.4.2 item 9: Modify keeps the edition; a Lite install downloads the Lite set.
    let models = match model_set_for(opts.model_mode, installed_edition(ctx)) {
        None => ModelsResult::Skipped,
        Some(set) => {
            let cat = resolve_catalog(opts.catalog.as_ref())?;
            let models_dir = resolve_models_dir(&ctx.home);

            // C6 / sweep 9 E2: Modify to Minimal removes the Full-only components Setup put there,
            // never ones the user added on the Models page under a Minimal or Later choice.
            let full_only: Vec<&str> = if opts.model_mode == ModelMode::Minimal {
                full_only_to_remove_on_modify(prev_mode, &models_dir, &cat)
                    .into_iter()
                    .map(|c| c.id.as_str())
                    .collect()
            } else {
                Vec::new()
            };

            // B1 / F1: download first WITHOUT holding SETUP_MUTEX and WITHOUT closing the app,
            // so at most one close/start pair happens per Modify.
            progress.step(Step::DownloadingModels);
            let early = std::cell::Cell::new(None::<bool>);
            let free_files = || free_model_files(ctx, progress, true, &early);
            let (result, downloaded_files) =
                download_models_set(&ctx.home, &cat, set, progress, &free_files);
            // Sweep 9 E5: closed for a file replacement, so it is started again below.
            let closed_for_replace = early.get().is_some();

            // Checkpoint 5b C2: after the point of no return only "Stop download" can end the
            // download early. It stops the models, not the Modify: the Full-only components are
            // still removed so the files match the saved Minimal mode.
            if result == ModelsResult::Cancelled && !full_only.is_empty() {
                log_line(
                    &ctx.home,
                    "modify: download stopped; still removing full-only models",
                );
            }
            {
                let need_remove = !full_only.is_empty();
                // Checkpoint 5b C4: reload also when components finished before a Stop.
                let need_reload = downloaded_files > 0;

                // F1: close/start at most once; if nothing is removed and nothing was downloaded,
                // do not close the app at all.
                // Sweep 8 S7-11: a reload alone only makes sense when the agent will be started
                // again; with /norun it would stop a running agent and leave it stopped.
                if need_remove
                    || closed_for_replace
                    || (need_reload && ctx.start_after && agent_running(ctx))
                {
                    if need_remove {
                        // F4: disable Cancel once removal starts.
                        progress.step(Step::RemovingModels);
                    }
                    // B1: hold SETUP_MUTEX only around close, removal, and restart.
                    let _mutex = acquire_setup_mutex(&ctx.home)?;
                    let agent_was_running = close_running_hooked(ctx)?;
                    let mut restart_on_exit = RestartAgentGuard {
                        ctx,
                        armed: (agent_was_running || closed_for_replace) && ctx.start_after,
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

/// Sweep 9 F4: the relay copy in `<home>\app\bin` sits outside the signed folder; check it
/// against the manifest entry of the install's `betterrecall-mcp.exe` right after copying. A copy
/// that does not match is removed (AI clients then fail to start it instead of running it).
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

/// Copies verified trust files `trust-2..=max_ver` shipped in the payload into
/// `<home>\cache\updates\trust\` when the stored chain is older, never downgrading stored trust.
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

fn start_agent(ctx: &Ctx) -> Result<(), InstallError> {
    record_hook(TestHookEvent::StartAgent);
    let agent = ctx.install_dir.join(InstallLayout::AGENT_EXE);
    log_line(&ctx.home, &format!("starting {}", agent.display()));
    if is_start_agent_stubbed() {
        return Ok(());
    }
    // Sweep 9 review 3: Setup still holds SETUP_MUTEX here; the flag makes this agent wait for
    // the release, where any other start exits at once.
    Command::new(&agent)
        .arg(InstallLayout::FROM_SETUP_FLAG)
        .current_dir(br_contracts::DataPaths::ensure_run_dir(&ctx.home))
        .spawn()
        .map_err(|e| InstallError::io(format!("starting {}", agent.display()), e))?;
    Ok(())
}

/// Starts `ui\BetterRecall.UI.exe --page home` (best effort; failures are only logged).
fn start_ui(ctx: &Ctx) {
    let ui = ctx.install_dir.join(InstallLayout::UI_EXE);
    log_line(&ctx.home, &format!("reopening {}", ui.display()));
    if is_start_agent_stubbed() || !ui.is_file() {
        return;
    }
    let mut cmd = Command::new(&ui);
    cmd.args(["--page", "home"])
        .current_dir(br_contracts::DataPaths::ensure_run_dir(&ctx.home));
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
        self.progress.bytes(done, total);
    }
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
    // Checkpoint 5b C4: components complete (manifest.json) before the download, so a Stop or
    // failure can still report the components that finished during this run.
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
    // Sweep 9 E1: the agent may be downloading into the same folder (Models page); wait for it
    // (Stop download still works) instead of failing on its .part file.
    let fetch_opts = InstallOptions::for_catalog(catalog).waiting_for_other_download();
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
            components.len(),
            catalog.bytes_for(set),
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
    // Sweep 9 E5: a file being replaced is open in the running app's worker. Close the app (the
    // caller starts it again afterwards) and finish the same download; its verified parts stay.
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

/// Refuses unsafe `home` paths before deleting BetterRecall data:
/// empty paths, drive/UNC roots, the user profile folder, and `%LOCALAPPDATA%` itself.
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

/// Deletes the allowlisted data in `home`. With `keep_models` the models folder stays and is
/// returned (when it exists).
fn delete_home_data(home: &Path, keep_models: bool) -> Result<Option<PathBuf>, InstallError> {
    validate_delete_data_home(home)?;
    if !home.exists() {
        return Ok(None);
    }

    // Read custom models_dir from settings.json before removing settings.json.
    let custom_models_dir = read_custom_models_dir(home);

    let default_models_dir = DataPaths::models_dir(home, &Settings::default());
    let keys_dir = DataPaths::key_file(home)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join("keys"));
    let cache_dir = DataPaths::compiled_cache(home)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join("cache"));

    let files = [
        DataPaths::store_db(home),
        home.join("store.db-wal"),
        home.join("store.db-shm"),
        DataPaths::settings_file(home),
        home.join("settings.json.bad"), // C8
        home.join("exports.pending"),   // C8
        home.join("capture-monitors.txt"),
        home.join("capture-monitors.txt.tmp"),
        DataPaths::agent_pid_file(home),
        // Sweep 12 Ec2: stored MCP "Always" approvals must not outlive "Delete my data".
        home.join("mcp-approvals.json"),
        home.join("mcp-approvals.json.tmp"),
        DataPaths::developer_mode_used_file(home),
    ];
    for file in files {
        remove_file_if_exists(&file)?;
    }

    // C8: check DataPaths::updates_dir; skip if cache is already removed whole
    let updates_dir = DataPaths::updates_dir(home);
    if updates_dir.exists() {
        remove_dir_all_if_exists(&updates_dir)?;
    }

    let dirs = [
        keys_dir,
        DataPaths::keyframes_dir(home),
        DataPaths::replays_dir(home),
        cache_dir,
        home.join("os-integrity"),
    ];
    for dir in dirs {
        remove_dir_all_if_exists(&dir)?;
    }

    let mut kept = None;
    if keep_models {
        let models = custom_models_dir
            .clone()
            .unwrap_or_else(|| default_models_dir.clone());
        kept = models.is_dir().then_some(models);
    } else {
        remove_dir_all_if_exists(&default_models_dir)?;
    }

    if let Some(custom_models) = custom_models_dir.filter(|_| !keep_models) {
        let home_prefix = normalized_dir_prefix(home);
        if path_is_under_prefix(&custom_models, &home_prefix)
            && !trim_trailing_seps(&custom_models)
                .eq_ignore_ascii_case(&trim_trailing_seps(&default_models_dir))
        {
            remove_dir_all_if_exists(&custom_models)?;
        }
    }

    // C8: remove <home>\app\bin\*.old-* relay copies (best effort; locked logged and skipped)
    let bin_dir = home.join("app").join("bin");
    if bin_dir.is_dir() {
        shims::sweep_old_files(&bin_dir, home);
        let _ = fs::remove_dir(&bin_dir);
        let _ = fs::remove_dir(home.join("app"));
    }

    Ok(kept)
}

/// Hardware check stage 2: benchmark the installed models and report the verdict. Never fails the
/// install; a missing worker or a failed run is only logged.
///
/// Lite (plan 0.4.2 item 9) skips it: the benchmark judges the image embedder, which the Lite set
/// does not have, and a Lite install is already the answer to a weak verdict.
/// Runs hardware check stage 2. Returns true when the benchmark rejected EmbeddingGemma 2 on
/// an Intel NPU and SigLIP 2 is not installed (0.4.3: SigLIP 2 is then downloaded).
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

/// 0.4.3: writes `<models>\selection.json` from this PC's hardware: the graphs of the backends
/// the worker can pick here, and SigLIP 2 left out unless an Intel NPU may need it. Exclusions
/// the agent made after a benchmark stay. On an NPU PC an installed SigLIP 2 stays too (the
/// agent removes it after a benchmark that does not choose it); a fresh one waits for stage 2.
fn write_model_selection(home: &Path, lite: bool, catalog: Option<&Catalog>) {
    let models_dir = resolve_models_dir(home);
    let profile = probe_hardware_profile();
    let had_file = br_fetch::Selection::path(&models_dir).is_file();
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
    // Sweep 13 N12: under the selection lock (the agent Setup just started may write it too).
    match br_fetch::Selection::update(&models_dir, |sel| {
        apply_hardware_selection(sel, &profile, had_file, siglip_present);
        apply_ocr_selection(sel, &models_dir, home, &profile, lite);
        apply_ner_selection(sel, &models_dir, home, cat);
    }) {
        Ok(sel) => log_line(
            home,
            &format!(
                "model selection: backends {:?}, intel_npu={}, siglip={}",
                sel.backends
                    .as_ref()
                    .map(|b| b.iter().map(|x| x.as_str()).collect::<Vec<_>>()),
                profile.intel_npu,
                if sel.wants_component(siglip) {
                    "kept"
                } else {
                    "left out"
                }
            ),
        ),
        Err(e) => log_line(home, &format!("model selection not written: {e}")),
    }
}

/// This PC's hardware, reduced to what decides the model selection.
pub(crate) fn probe_hardware_profile() -> br_fetch::HardwareProfile {
    let hw = crate::hwcheck::probe();
    crate::hwcheck::hardware_profile(&hw, crate::hwcheck::intel_cpu())
}

/// The hardware part of `selection.json` ([`write_model_selection`]): this PC's backends, and
/// SigLIP 2 left out unless an Intel NPU may need it and it is already on disk or chosen.
pub(crate) fn apply_hardware_selection(
    sel: &mut br_fetch::Selection,
    profile: &br_fetch::HardwareProfile,
    had_file: bool,
    siglip_present: bool,
) {
    sel.backends = br_fetch::Selection::for_hardware(profile).backends;
    if !profile.intel_npu || (!had_file && !siglip_present) {
        sel.exclude(br_fetch::selection::SIGLIP, None);
    }
    // 0.4.5 (user decision D1): every OCR recogniser is installed; scripts an earlier version
    // pruned after a benchmark come back with this setup's download.
    sel.exclude_files.remove("ocr");
    sel.exclude_components.remove("ocr");
}

/// 0.4.5-beta.part2: of the OCR recognisers, only the one `ocr.model`/`ocr.precision` (from a
/// kept `settings.json`, else the defaults) choose for this PC and edition is downloaded.
pub(crate) fn apply_ocr_selection(
    sel: &mut br_fetch::Selection,
    models_dir: &Path,
    home: &Path,
    profile: &br_fetch::HardwareProfile,
    lite: bool,
) {
    let value: Option<serde_json::Value> = std::fs::read_to_string(DataPaths::settings_file(home))
        .ok()
        .and_then(|raw| serde_json::from_str(&br_contracts::strip_jsonc(&raw)).ok());
    let get = |key: &str| -> String {
        value
            .as_ref()
            .and_then(|v| v.get("ocr")?.get(key)?.as_str().map(str::to_string))
            .unwrap_or_else(|| "auto".to_string())
    };
    let (model, precision, device) = (get("model"), get("precision"), get("device"));
    let wanted = br_contracts::ocr_models::wanted_files(
        &model,
        &precision,
        &device,
        lite,
        profile.intel_npu,
        profile.intel_gpu,
    );
    let dir = models_dir.join("ocr");
    let keep =
        br_contracts::ocr_models::keep_files(&model, lite, &wanted, |f| dir.join(f).is_file());
    sel.keep_only_in("ocr", &br_contracts::ocr_models::choice_files(), &keep);
}

/// Of the NER model variants, only the one for this PC's NER device setting (from a kept
/// `settings.json`, else the defaults -> CPU `model.int8.onnx`) is downloaded. A file counts as
/// on disk only when its size matches the catalog entry for `ner/<file>` (so an older stock
/// `model.onnx` on an upgrade does not cause a CPU PC to keep and re-download the new one).
pub(crate) fn apply_ner_selection(
    sel: &mut br_fetch::Selection,
    models_dir: &Path,
    home: &Path,
    catalog: Option<&Catalog>,
) {
    let value: Option<serde_json::Value> = std::fs::read_to_string(DataPaths::settings_file(home))
        .ok()
        .and_then(|raw| serde_json::from_str(&br_contracts::strip_jsonc(&raw)).ok());
    let get = |section: &str, key: &str| -> String {
        value
            .as_ref()
            .and_then(|v| v.get(section)?.get(key)?.as_str().map(str::to_string))
            .unwrap_or_else(|| "auto".to_string())
    };
    let on_cpu = br_contracts::ner_models::uses_cpu_file(
        &get("ocr", "device"),
        &get("inference", "device"),
        &get("inference", "nerPrecision"),
    );
    let dir = models_dir.join("ner");
    let comp = catalog.and_then(|c| c.component("ner"));
    let keep = br_contracts::ner_models::keep_files(on_cpu, |f| {
        let Some(expected) = comp
            .and_then(|c| c.files.iter().find(|cf| cf.path == f))
            .map(|cf| cf.size)
        else {
            return false;
        };
        std::fs::metadata(dir.join(f))
            .map(|m| m.is_file() && m.len() == expected)
            .unwrap_or(false)
    });
    sel.keep_only_in("ner", &br_contracts::ner_models::choice_files(), &keep);
}

/// Sweep 13 N11: the selection [`write_model_selection`] will write, without writing it, so
/// size labels and the free-space check count what this PC really downloads.
pub(crate) fn planned_selection(
    models_dir: &Path,
    profile: &br_fetch::HardwareProfile,
    home: &Path,
    lite: bool,
    catalog: Option<&Catalog>,
) -> br_fetch::Selection {
    let had_file = br_fetch::Selection::path(models_dir).is_file();
    let siglip_present = models_dir
        .join(br_fetch::selection::SIGLIP)
        .join("manifest.json")
        .is_file();
    let mut sel = br_fetch::Selection::load(models_dir);
    apply_hardware_selection(&mut sel, profile, had_file, siglip_present);
    apply_ocr_selection(&mut sel, models_dir, home, profile, lite);
    apply_ner_selection(&mut sel, models_dir, home, catalog);
    sel
}

/// Sweep 13 N11: download size of `set` under `planned` (catalog total without one).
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

/// 0.4.3 two-phase NPU fallback: stage 2 showed EmbeddingGemma 2 failing on the Intel NPU, so
/// SigLIP 2 (the image model that runs there) is taken into the selection and downloaded.
fn fetch_siglip_after_stage2(home: &Path, catalog: &Catalog, progress: &dyn Progress) {
    let models_dir = resolve_models_dir(home);
    let siglip = br_fetch::selection::SIGLIP;
    let Some(comp) = catalog.component(siglip) else {
        return;
    };
    if let Err(e) = br_fetch::Selection::update(&models_dir, |sel| {
        sel.include(catalog, siglip, None);
    }) {
        log_line(
            home,
            &format!("SigLIP 2 not downloaded: selection.json: {e}"),
        );
        return;
    }
    progress.step(Step::DownloadingModels);
    let bridge = InstallerFetchProgress {
        progress,
        done: AtomicU64::new(0),
        total: AtomicU64::new(0),
    };
    let opts = InstallOptions::for_catalog(catalog).waiting_for_other_download();
    match install_components(&models_dir, &[comp], &opts, &bridge, &|| {
        progress.stop_models_requested()
    }) {
        Ok(r) => log_line(
            home,
            &format!(
                "SigLIP 2 downloaded: files={}, bytes={}",
                r.downloaded_files, r.bytes_downloaded
            ),
        ),
        Err(e) => log_line(
            home,
            &format!("SigLIP 2 download failed (the Models page offers it): {e}"),
        ),
    }
}

/// `inference.imageTokens` from `settings.json`, or the concrete fallback (`140`) for Automatic/missing.
fn configured_image_tokens(home: &Path) -> i32 {
    fs::read_to_string(DataPaths::settings_file(home))
        .map(|raw| image_tokens_from_settings(&raw))
        .unwrap_or(br_contracts::IMAGE_TOKEN_FALLBACK)
}

/// Token budgets the worker accepts (`WorkerSettings::TOKEN_BUDGETS`).
const IMAGE_TOKEN_BUDGETS: [i32; 3] = br_contracts::IMAGE_TOKEN_BUDGETS;

/// Sweep 9 C5: reads `inference.imageTokens` the way the worker's `--bench-once` does (one key
/// of the wrong type elsewhere in the file keeps every other key), so stage 2 judges the
/// measured run with the token budget it really used. Automatic (0), unknown or invalid values give 140.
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

fn read_custom_models_dir(home: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(DataPaths::settings_file(home)).ok()?;
    let stripped = strip_jsonc(&raw);
    let settings: Settings = serde_json::from_str(&stripped).ok()?;
    Some(DataPaths::models_dir(home, &settings))
}

fn remove_file_if_exists(path: &Path) -> Result<(), InstallError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(InstallError::io(
            format!("removing {}", path.display()),
            e,
        )),
    }
}

fn remove_dir_all_if_exists(path: &Path) -> Result<(), InstallError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(InstallError::io(
            format!("removing {}", path.display()),
            e,
        )),
    }
}

fn trim_trailing_seps(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string()
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let mut len = 0usize;
        while *pwstr.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(pwstr.0, len);
        let s = OsString::from_wide(slice);
        CoTaskMemFree(Some(pwstr.0.cast()));
        Some(PathBuf::from(s))
    }
}

/// Compares two semantic version strings (`major.minor.patch[-prerelease][+build]`).
/// Pre-release versions (e.g. `0.3.0-dev`) sort strictly below the matching release (`0.3.0`).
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

/// Copies the first `len` bytes of the running installer (the PE stub) into
/// `<install_dir>\BetterRecall-Setup.exe`.
///
/// When the running installer is Authenticode-signed, zeroes the PE optional header
/// `CheckSum` and `IMAGE_DIRECTORY_ENTRY_SECURITY` data directory entry in the copy so it is
/// byte-identical to the unsigned stub hashed in `integrity.json`. The installed
/// `BetterRecall-Setup.exe` (invoked for Modify and Uninstall) is therefore unsigned; signing
/// the stub before packing and restoring its original header values is tracked as a 1.0
/// follow-up in `docs/release-signing.md`.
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

// F4: schedule cleanup for old install folder left behind, with RunOnce fallback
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
    // F4: MoveFileExW failed; fall back to HKCU RunOnce BetterRecallCleanup
    let is_old_folder = old_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(crate::swap::OLD_PREFIX));
    let is_parent_match = old_dir.parent() == ctx.install_dir.parent();
    if is_old_folder && is_parent_match {
        let cmd = format!("cmd.exe /d /c rmdir /s /q \"{}\"", old_dir.display());
        match registry::write_run_once_cleanup(ctx, &cmd) {
            Ok(()) => {
                log_line(
                    &ctx.home,
                    &format!(
                        "uninstall: scheduled RunOnce cleanup for {}",
                        old_dir.display()
                    ),
                );
                return true;
            }
            Err(e) => {
                log_line(
                    &ctx.home,
                    &format!("uninstall: failed to write RunOnce cleanup: {e}"),
                );
            }
        }
    }
    log_line(
        &ctx.home,
        &format!(
            "uninstall: folder {} left behind (could not schedule cleanup)",
            old_dir.display()
        ),
    );
    false
}

fn schedule_or_delete_tree(ctx: &Ctx, dir: &Path) {
    let mut dirs_postorder = Vec::new();
    collect_and_delete(ctx, dir, &mut dirs_postorder);
    for d in dirs_postorder {
        if fs::remove_dir(&d).is_err() {
            schedule_delete_on_reboot(ctx, &d);
        }
    }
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
    // In dev / test prefix runs, never touch real HKLM PendingFileRenameOperations.
    if !ctx.reg_prefix.is_empty() {
        return false;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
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

// B1: acquire_setup_lock for installer-vs-installer exclusion
fn acquire_setup_lock(home: &Path) -> Result<OwnedMutex, InstallError> {
    let name = PipeNames::setup_lock_for(home);
    let wide: Vec<u16> = OsString::from(&name).encode_wide().chain(Some(0)).collect();
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }.map_err(|e| {
        InstallError::io(
            format!("creating setup lock '{name}'"),
            io::Error::from_raw_os_error(e.code().0),
        )
    })?;
    let last = unsafe { GetLastError() };
    if last == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        // N4: setup.log line `setup already running (mutex held)`; make sure the log is opened before that check so the line lands.
        log_line(home, "setup already running (mutex held)");
        return Err(InstallError::AlreadyRunning);
    }
    Ok(OwnedMutex {
        handle,
        is_setup_mutex: false,
    })
}

fn acquire_setup_mutex(home: &Path) -> Result<OwnedMutex, InstallError> {
    let name = PipeNames::setup_mutex_for(home);
    let wide: Vec<u16> = OsString::from(&name).encode_wide().chain(Some(0)).collect();
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }.map_err(|e| {
        InstallError::io(
            format!("creating setup mutex '{name}'"),
            io::Error::from_raw_os_error(e.code().0),
        )
    })?;
    let last = unsafe { GetLastError() };
    if last == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        log_line(home, "setup already running (mutex held)");
        return Err(InstallError::AlreadyRunning);
    }
    record_hook(TestHookEvent::AcquireSetupMutex);
    Ok(OwnedMutex {
        handle,
        is_setup_mutex: true,
    })
}

// C1 installer half: report result to agent
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct LastInstallReport<'a> {
    version: &'a str,
    exit_code: i32,
    utc: String,
}

pub fn report_last_install(home: &Path, version: &str, exit_code: i32) {
    let updates_dir = DataPaths::updates_dir(home);
    if fs::create_dir_all(&updates_dir).is_err() {
        return;
    }
    let target = updates_dir.join("last-install.json");
    let tmp = updates_dir.join(format!("last-install-{}.tmp", std::process::id()));
    let report = LastInstallReport {
        version,
        exit_code,
        utc: crate::log::utc_now(),
    };
    let Ok(json) = serde_json::to_string(&report) else {
        return;
    };
    if fs::write(&tmp, json.as_bytes()).is_err() {
        return;
    }
    if fs::rename(&tmp, &target).is_err() {
        let _ = fs::remove_file(&target);
        let _ = fs::rename(&tmp, &target);
    }
    let _ = fs::remove_file(&tmp);
}

struct OwnedMutex {
    handle: HANDLE,
    is_setup_mutex: bool,
}

impl Drop for OwnedMutex {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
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

    /// 0.4.5 D1: OCR scripts pruned by 0.4.3/0.4.4 are selected again; other exclusions stay.
    #[test]
    fn hardware_selection_brings_back_pruned_ocr_scripts() {
        let mut sel = br_fetch::Selection::default();
        sel.exclude("ocr", Some(&["rec-korean.onnx".to_string(), "dict-korean.txt".to_string()]));
        sel.exclude("nsfw-classifier", Some(&["model_fp16.onnx".to_string()]));
        let profile = br_fetch::HardwareProfile::default();
        apply_hardware_selection(&mut sel, &profile, true, false);
        assert!(!sel.exclude_files.contains_key("ocr"));
        assert!(sel.exclude_files.contains_key("nsfw-classifier"));
        assert!(sel.wants_component("ocr"));
    }
    use zip::CompressionMethod;
    use zip::write::{SimpleFileOptions, ZipWriter};

    #[test]
    fn image_tokens_read_leniently_like_the_worker_c5() {
        // One wrong-typed key elsewhere keeps the user's token budget (strict parse gave 140).
        let raw = r#"{"capture": {"intervalMs": "2000"}, "inference": {"imageTokens": 280}}"#;
        assert_eq!(image_tokens_from_settings(raw), 280);
        assert_eq!(image_tokens_from_settings(r#"{"inference": {"imageTokens": 70}}"#), 70);
        assert_eq!(image_tokens_from_settings(r#"{"inference": {"imageTokens": 0}}"#), 140);
        assert_eq!(image_tokens_from_settings(r#"{"inference": {"imageTokens": 99}}"#), 140);
        assert_eq!(image_tokens_from_settings(r#"{"inference": {"imageTokens": "x"}}"#), 140);
        assert_eq!(image_tokens_from_settings("not json"), 140);
        // JSONC comments and trailing commas, as the agent writes and users edit.
        assert_eq!(
            image_tokens_from_settings("{\n // c\n \"inference\": {\"imageTokens\": 280,},\n}"),
            280
        );
    }

    #[test]
    fn separate_volume_models_dir_checks_each_volume_s7_8() {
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

        // App volume has 2000 B (enough for 110 B app, less than 100_000 B models);
        // model volume has 50_000 B -> must fail on the model volume with needed == 100_000.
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

        // Model volume has 200_000 B while app volume still has 2000 B -> must succeed.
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
