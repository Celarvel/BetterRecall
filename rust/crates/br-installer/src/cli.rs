// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! CLI argument parsing, silent execution, and interactive Aero Wizard dispatch.

use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use br_contracts::{Edition, InstallLayout};
use br_fetch::Catalog;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_OK, MESSAGEBOX_STYLE, MessageBoxW,
};
use windows::core::PCWSTR;

use crate::ctx::Ctx;
use crate::edition::{effective_build, resolve_edition};
use crate::error::{InstallError, exit_code};
use crate::extract::read_install_marker;
use crate::install::{
    InstallOpts, ModelMode, ModelsResult, ModifyOpts, Outcome, UninstallOpts,
    detect_existing_model_mode, effective_model_mode, install, modify_with_progress, uninstall,
};
use crate::log::log_line;
use crate::progress::NoProgress;
use crate::rollback;
use crate::running::{normalized_dir_prefix, path_is_under_prefix};
use crate::start_check;
use crate::strings;
use crate::wizard;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Uninstall,
    Modify,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliArgs {
    pub silent: bool,
    pub action: Action,
    pub no_run: bool,
    pub auto: bool,
    pub allow_downgrade: bool,
    pub model_mode: Option<ModelMode>,
    pub edition: Option<Edition>,
    pub delete_data: bool,
    pub keep_models: bool,
    pub dev_root: Option<PathBuf>,
    pub dev_reg_prefix: Option<String>,
    pub dev_models_catalog: Option<PathBuf>,
    pub dev_models_url: Option<String>,
    pub dev_windows_build: Option<u32>,
    pub dev_start: bool,
    pub relaunched: bool,
    pub model_plan: Option<(u32, PathBuf)>,
}

pub const RELAUNCHED_FLAG: &str = "--relaunched";

pub fn parse_args<I, S>(args: I) -> Result<CliArgs, InstallError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut silent = false;
    let mut action: Option<Action> = None;
    let mut no_run = false;
    let mut auto = false;
    let mut allow_downgrade = false;
    let mut model_mode: Option<ModelMode> = None;
    let mut edition: Option<Edition> = None;
    let mut dev_windows_build: Option<u32> = None;
    let mut dev_start = false;
    let mut delete_data = false;
    let mut keep_models = false;
    let mut dev_root: Option<PathBuf> = None;
    let mut dev_reg_prefix: Option<String> = None;
    let mut dev_models_catalog: Option<PathBuf> = None;
    let mut dev_models_url: Option<String> = None;
    let mut relaunched = false;
    let mut plan_format: Option<u32> = None;
    let mut plan_out: Option<PathBuf> = None;

    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let arg = raw.as_ref();
        let flag = strip_flag_prefix(arg)
            .ok_or_else(|| InstallError::Usage(format!("unexpected argument: {arg}")))?;

        if let Some((name, val)) = flag.split_once('=')
            && name.eq_ignore_ascii_case("models")
        {
            let parsed = ModelMode::parse(val).ok_or_else(|| {
                InstallError::Usage(format!(
                    "invalid /models value '{val}' (expected full, minimal, or later)"
                ))
            })?;
            model_mode = Some(parsed);
            continue;
        }
        if let Some((name, val)) = flag.split_once('=')
            && name.eq_ignore_ascii_case("edition")
        {
            let v = val.trim();
            if !v.eq_ignore_ascii_case("lite") && !v.eq_ignore_ascii_case("full") {
                return Err(InstallError::Usage(format!(
                    "invalid /edition value '{val}' (expected lite or full)"
                )));
            }
            edition = Some(Edition::parse(v));
            continue;
        }
        if let Some((name, val)) = flag.split_once('=')
            && name.eq_ignore_ascii_case("dev-windows-build")
        {
            let build = val.trim().parse::<u32>().map_err(|_| {
                InstallError::Usage(format!(
                    "invalid /dev-windows-build value '{val}' (expected a build number)"
                ))
            })?;
            dev_windows_build = Some(build);
            continue;
        }

        match flag.to_ascii_lowercase().as_str() {
            "s" => silent = true,
            "uninstall" => {
                if action.is_some_and(|a| a != Action::Uninstall) {
                    return Err(InstallError::Usage(
                        "cannot combine /uninstall and /modify".to_string(),
                    ));
                }
                action = Some(Action::Uninstall);
            }
            "modify" => {
                if action.is_some_and(|a| a != Action::Modify) {
                    return Err(InstallError::Usage(
                        "cannot combine /uninstall and /modify".to_string(),
                    ));
                }
                action = Some(Action::Modify);
            }
            "norun" => no_run = true,
            "auto" => auto = true,
            "allowdowngrade" => allow_downgrade = true,
            "deletedata" => delete_data = true,
            "keepmodels" => keep_models = true,
            "relaunched" => relaunched = true,
            "dev-start" => dev_start = true,
            "model-plan" => {
                let val = iter.next().and_then(|v| v.as_ref().parse::<u32>().ok()).filter(|n| *n > 0);
                plan_format = Some(val.ok_or_else(|| {
                    InstallError::Usage("--model-plan requires the plan format number".to_string())
                })?);
            }
            "model-plan-out" => {
                let val = iter.next().ok_or_else(|| {
                    InstallError::Usage("--model-plan-out requires a file path".to_string())
                })?;
                plan_out = Some(PathBuf::from(val.as_ref()));
            }
            "dev-root" => {
                let val = iter.next().ok_or_else(|| {
                    InstallError::Usage("--dev-root requires a directory path".to_string())
                })?;
                dev_root = Some(PathBuf::from(val.as_ref()));
            }
            "dev-reg-prefix" => {
                let val = iter.next().ok_or_else(|| {
                    InstallError::Usage("--dev-reg-prefix requires a registry key path".to_string())
                })?;
                dev_reg_prefix = Some(val.as_ref().to_string());
            }
            "dev-models-catalog" => {
                let val = iter.next().ok_or_else(|| {
                    InstallError::Usage("--dev-models-catalog requires a file path".to_string())
                })?;
                dev_models_catalog = Some(PathBuf::from(val.as_ref()));
            }
            "dev-models-url" => {
                let val = iter.next().ok_or_else(|| {
                    InstallError::Usage("--dev-models-url requires a URL".to_string())
                })?;
                dev_models_url = Some(val.as_ref().to_string());
            }
            _ => {
                return Err(InstallError::Usage(format!("unknown flag: {arg}")));
            }
        }
    }

    if dev_root.is_some() != dev_reg_prefix.is_some() {
        return Err(InstallError::Usage(
            "--dev-root and --dev-reg-prefix must be supplied together".to_string(),
        ));
    }
    if dev_start && dev_root.is_none() {
        return Err(InstallError::Usage(
            "/dev-start requires --dev-root and --dev-reg-prefix".to_string(),
        ));
    }
    if dev_windows_build.is_some() && dev_root.is_none() {
        return Err(InstallError::Usage(
            "/dev-windows-build requires --dev-root and --dev-reg-prefix".to_string(),
        ));
    }
    if (dev_models_catalog.is_some() || dev_models_url.is_some()) && dev_root.is_none() {
        return Err(InstallError::Usage(
            "--dev-models-catalog and --dev-models-url require --dev-root and --dev-reg-prefix"
                .to_string(),
        ));
    }
    if let Some(ref url) = dev_models_url
        && !br_fetch::is_allowed_url(url)
    {
        return Err(InstallError::Usage(format!(
            "--dev-models-url '{url}' is not an allowed URL"
        )));
    }

    let resolved_action = action.unwrap_or(Action::Install);
    if delete_data && resolved_action != Action::Uninstall {
        return Err(InstallError::Usage(
            "/deletedata can only be used with /uninstall".to_string(),
        ));
    }
    if keep_models && !delete_data {
        return Err(InstallError::Usage(
            "/keepmodels can only be used with /uninstall /deletedata".to_string(),
        ));
    }
    if model_mode.is_some() && resolved_action == Action::Uninstall {
        return Err(InstallError::Usage(
            "/models cannot be used with /uninstall".to_string(),
        ));
    }
    if edition.is_some() && resolved_action != Action::Install {
        return Err(InstallError::Usage(
            "/edition cannot be used with /uninstall or /modify".to_string(),
        ));
    }

    let model_plan = match (plan_format, plan_out) {
        (None, None) => None,
        (Some(format), Some(out)) if silent && action.is_none() => Some((format, out)),
        _ => {
            return Err(InstallError::Usage(
                "--model-plan and --model-plan-out must be used together, with /S only".to_string(),
            ));
        }
    };

    Ok(CliArgs {
        silent,
        action: resolved_action,
        no_run,
        auto,
        allow_downgrade,
        model_mode,
        edition,
        delete_data,
        keep_models,
        dev_root,
        dev_reg_prefix,
        dev_models_catalog,
        dev_models_url,
        dev_windows_build,
        dev_start,
        relaunched,
        model_plan,
    })
}

fn strip_flag_prefix(arg: &str) -> Option<&str> {
    arg.strip_prefix("--")
        .or_else(|| arg.strip_prefix('/'))
        .or_else(|| arg.strip_prefix('-'))
}

pub fn installed_copy_modifies(mut args: CliArgs, exe: Option<&Path>, install_dirs: &[PathBuf]) -> CliArgs {
    let installed = |p: &Path| {
        let real = InstallLayout::real_path(p);
        install_dirs
            .iter()
            .any(|d| path_is_under_prefix(&real, &normalized_dir_prefix(&InstallLayout::real_path(d))))
    };
    if args.action == Action::Install
        && args.edition.is_none()
        && exe.is_some_and(|p| installed(p) && crate::read_trailer(p).is_err())
    {
        args.action = Action::Modify;
    }
    args
}

pub fn run_main() -> i32 {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(&raw_args) {
        Ok(a) => a,
        Err(e) => {
            if !raw_args.iter().any(|a| {
                strip_flag_prefix(a).is_some_and(|f| f.eq_ignore_ascii_case("s"))
            }) {
                show_message(&e.to_string(), MB_OK | MB_ICONERROR);
            }
            return e.exit_code();
        }
    };

    let mut ctx = match build_ctx(&args) {
        Ok(c) => c,
        Err(e) => {
            if !args.silent {
                show_message(&e.to_string(), MB_OK | MB_ICONERROR);
            }
            return e.exit_code();
        }
    };

    let exe = std::env::current_exe().ok();
    if let Some((_, out)) = &args.model_plan {
        let written = exe
            .as_deref()
            .ok_or_else(|| InstallError::Other("resolving current executable path".to_string()))
            .and_then(|exe| load_dev_catalog(&args).and_then(|cat| crate::install::write_model_plan(&ctx, exe, cat.as_ref(), out)));
        return match written {
            Ok(()) => exit_code::OK,
            Err(e) => {
                log_line(&ctx.home, &format!("model plan not written: {e}"));
                e.exit_code()
            }
        };
    }
    let mut install_dirs = crate::registry::registered_install_dirs(&ctx);
    install_dirs.push(ctx.install_dir.clone());
    let args = installed_copy_modifies(args, exe.as_deref(), &install_dirs);
    if args.action == Action::Install
        && !args.silent
        && let Some(Err(e)) = exe.as_deref().map(crate::read_trailer)
    {
        log_line(&ctx.home, &format!("install refused before UI: {e}"));
        show_message(&e.to_string(), MB_OK | MB_ICONERROR);
        return e.exit_code();
    }

    if args.action == Action::Install && crate::install::restore_interrupted_install(&ctx) {
        ctx.use_registered_dir();
    }

    // PRIVACY: Refuse to modify an install that fails integrity verification before showing UI.
    if args.action == Action::Modify
        && let Some(v1) = br_integrity::embedded_trust_root()
    {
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
        });
        if let Err(e) = check {
            let err = InstallError::Integrity(e.to_string());
            log_line(
                &ctx.home,
                &format!("modify refused before UI: install integrity check failed: {e}"),
            );
            if !args.silent {
                show_message(&err.to_string(), MB_OK | MB_ICONERROR);
            }
            return err.exit_code();
        }
    }

    if args.action == Action::Uninstall && should_relaunch_uninstall(&ctx, &args) {
        let me = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                let err = InstallError::io("resolving current executable path", e);
                if !args.silent {
                    show_message(&err.to_string(), MB_OK | MB_ICONERROR);
                }
                return err.exit_code();
            }
        };
        if let Err(e) = relaunch_from_temp(&ctx.temp_dir, &ctx.home, &me, &raw_args) {
            if !args.silent {
                show_message(&e.to_string(), MB_OK | MB_ICONERROR);
            }
            return e.exit_code();
        }
        return exit_code::OK;
    }

    if args.relaunched
        && let Ok(me) = std::env::current_exe()
    {
        sweep_stale_uninstall_temp(&ctx.temp_dir, &me);
    }

    let code = if !args.silent {
        wizard::run_wizard(ctx.clone(), args.clone())
    } else {
        let old = crate::extract::read_install_marker(&ctx.install_dir).map(|m| m.version);
        match exe.as_deref().filter(|_| args.action == Action::Install).and_then(|e| refuse_repeat(&ctx, &args, e)) {
            Some(code) => code,
            None => finish_silent(&ctx, args.action, old.as_deref(), dispatch_silent(&ctx, &args)),
        }
    };

    if args.relaunched {
        schedule_self_delete(&ctx.temp_dir);
    }

    code
}

pub fn build_ctx(args: &CliArgs) -> Result<Ctx, InstallError> {
    let mut ctx = match (&args.dev_root, &args.dev_reg_prefix) {
        (Some(root), Some(prefix)) => Ctx::from_dev_root(root, prefix)?,
        _ => Ctx::production(),
    };
    ctx.use_registered_dir();
    if args.dev_start {
        ctx.start_after = true;
    }
    if args.no_run {
        ctx.start_after = false;
    }
    ctx.keep_old = args.silent && args.action == Action::Install && ctx.start_after;
    ctx.reopen_ui = !args.auto;
    Ok(ctx)
}

fn should_relaunch_uninstall(ctx: &Ctx, args: &CliArgs) -> bool {
    !args.relaunched
        && std::env::current_exe()
            .ok()
            .is_some_and(|me| path_is_under_prefix(&me, &normalized_dir_prefix(&ctx.install_dir)))
}

pub(crate) fn load_dev_catalog(args: &CliArgs) -> Result<Option<Catalog>, InstallError> {
    match (&args.dev_models_catalog, &args.dev_models_url) {
        (None, None) => Ok(None),
        (Some(path), url_opt) => {
            let raw = fs::read_to_string(path).map_err(|e| {
                InstallError::io(format!("reading dev catalog {}", path.display()), e)
            })?;
            let mut cat =
                Catalog::from_json(&raw).map_err(|e| InstallError::Models(e.to_string()))?;
            if let Some(url) = url_opt {
                cat = cat.with_base_url_for_test(url.as_str());
            }
            Ok(Some(cat))
        }
        (None, Some(url)) => {
            let cat = Catalog::embedded()
                .map_err(|e| InstallError::Models(e.to_string()))?
                .with_base_url_for_test(url.as_str());
            Ok(Some(cat))
        }
    }
}

fn refuse_repeat(ctx: &Ctx, args: &CliArgs, exe: &Path) -> Option<i32> {
    let version = crate::read_trailer(exe).and_then(|t| crate::payload::read_setup_manifest(exe, &t)).ok()?.version;
    if !rollback::is_repeat_by_old_app(ctx, exe, &version, args.auto, rollback::idle_time()) {
        return None;
    }
    log_line(&ctx.home, &format!("install refused: {version} did not start here before, and nobody asked for it"));
    crate::install::report_last_install(&ctx.home, &version, exit_code::PUT_BACK);
    Some(exit_code::PUT_BACK)
}

fn finish_silent(ctx: &Ctx, action: Action, old: Option<&str>, result: Result<Outcome, InstallError>) -> i32 {
    let code = result.as_ref().map_or_else(InstallError::exit_code, |_| exit_code::OK);
    if action != Action::Install || !ctx.start_after || matches!(result, Err(InstallError::AlreadyRunning)) {
        return code;
    }
    let installed = match &result {
        Ok(Outcome::Installed { version, .. }) if old.is_some_and(|v| v != version.as_str()) => Some(version.clone()),
        _ => None,
    };
    // LOCK: a second Setup must not exchange the folders while this one decides which of them stays.
    let Ok(lock) = crate::install::acquire_setup_lock(&ctx.home) else {
        return code;
    };
    let kept = rollback::kept(&ctx.home, &ctx.install_dir);
    let Some(version) = kept.as_ref().map(|k| k.new.clone()).or(installed) else {
        return code;
    };
    let start_again = || {
        let started = crate::install::start_agent(ctx);
        if let Err(e) = &started {
            log_line(&ctx.home, &format!("starting it again failed: {e}"));
        }
        started.is_ok()
    };
    if start_check::version_starts(ctx, &version, &start_again) {
        if let Some(k) = &kept {
            rollback::drop_kept(ctx, k);
        }
        return code;
    }
    let put_back = kept.as_ref().map(|k| (k, rollback::put_back(ctx, k)));
    if let Some((k, Ok(()))) = put_back {
        let is_running = start_check::version_starts(ctx, &k.old, &start_again);
        drop(lock);
        start_check::tell_put_back(ctx, k, is_running);
        return exit_code::PUT_BACK;
    }
    if let Some((k, Err(e))) = put_back {
        log_line(&ctx.home, &format!("putting {} back failed: {e}", k.old));
        crate::install::report_last_install(&ctx.home, &version, exit_code::NOT_STARTED);
    }
    drop(lock);
    start_check::tell_not_started(ctx, &version);
    exit_code::NOT_STARTED
}

fn dispatch_silent(ctx: &Ctx, args: &CliArgs) -> Result<Outcome, InstallError> {
    let exe = std::env::current_exe()
        .map_err(|e| InstallError::io("resolving current executable path", e))?;
    dispatch_silent_for_exe(ctx, args, &exe)
}

pub fn dispatch_silent_for_exe(
    ctx: &Ctx,
    args: &CliArgs,
    exe: &Path,
) -> Result<Outcome, InstallError> {
    let dev_catalog = load_dev_catalog(args)?;
    let outcome = match args.action {
        Action::Install => {
            let hw = crate::hwcheck::probe();
            let verdict = crate::hwcheck::evaluate(&hw);
            log_line(&ctx.home, &verdict.log_line(&hw));
            let build = effective_build(args.dev_windows_build);
            let fresh = read_install_marker(&ctx.install_dir).is_none()
                && crate::edition::kept_data_edition(ctx).is_none();
            let edition = match resolve_edition(build, args.edition, fresh, verdict.is_weak()) {
                Ok(e) => e,
                Err(e) => {
                    log_line(
                        &ctx.home,
                        &format!("install refused (exit {}): {e}", e.exit_code()),
                    );
                    return Err(e);
                }
            };
            log_line(
                &ctx.home,
                &format!(
                    "edition: build={build} fresh={fresh} cli={:?} -> {}",
                    args.edition.map(Edition::as_str),
                    edition.map_or("keep", Edition::as_str)
                ),
            );
            let (model_mode, skip_model_download) = match args.model_mode {
                Some(explicit) => (explicit, false),
                None => match detect_existing_model_mode(ctx, dev_catalog.as_ref()) {
                    Some(existing) => (existing, true),
                    None => (ModelMode::Later, false),
                },
            };
            install(
                ctx,
                exe,
                &InstallOpts {
                    allow_downgrade: args.allow_downgrade,
                    model_mode,
                    skip_model_download,
                    edition,
                    catalog: dev_catalog,
                    trust_root: None,
                },
            )?
        }
        Action::Uninstall => uninstall(
            ctx,
            &UninstallOpts {
                delete_data: args.delete_data,
                keep_models: args.keep_models,
                trust_root: None,
            },
        )?,
        Action::Modify => {
            let model_mode = args
                .model_mode
                .unwrap_or_else(|| effective_model_mode(ctx, dev_catalog.as_ref()));
            modify_with_progress(
                ctx,
                &ModifyOpts {
                    model_mode,
                    catalog: dev_catalog,
                    trust_root: None,
                },
                &NoProgress,
            )?
        }
    };

    match &outcome {
        Outcome::Installed { models, .. } | Outcome::Modified { models, .. } => match models {
            ModelsResult::Complete | ModelsResult::Skipped => Ok(outcome),
            ModelsResult::LoadsLater => {
                log_line(&ctx.home, "silent run finished; the new models are fetched later (exit 0)");
                Ok(outcome)
            }
            ModelsResult::Offline => {
                log_line(&ctx.home, "silent run finished with models offline (exit 0)");
                Ok(outcome)
            }
            ModelsResult::Cancelled => {
                log_line(
                    &ctx.home,
                    "silent run finished with model download cancelled (exit 0)",
                );
                Ok(outcome)
            }
            ModelsResult::Failed(reason) => {
                log_line(
                    &ctx.home,
                    &format!("silent run finished with model download failure (exit 9): {reason}"),
                );
                Err(InstallError::Models(reason.clone()))
            }
        },
        Outcome::Uninstalled { data_left, .. }
            if data_left.tpm_key
                || !data_left.folders.is_empty()
                || data_left.files.iter().any(|p| !p.starts_with(ctx.home.join("app"))) =>
        {
            Err(InstallError::Other(strings::finish_uninstalled_data_left(data_left)))
        }
        _ => Ok(outcome),
    }
}

fn relaunch_from_temp(
    temp_dir: &Path,
    home: &Path,
    me: &Path,
    raw_args: &[String],
) -> Result<(), InstallError> {
    fs::create_dir_all(temp_dir).map_err(|e| {
        InstallError::io(
            format!("creating temp folder {}", temp_dir.display()),
            e,
        )
    })?;
    let copy = temp_dir.join(format!(
        "BetterRecall-uninstall-{}.exe",
        std::process::id()
    ));
    fs::copy(me, &copy)
        .map_err(|e| InstallError::io(format!("copying the uninstaller to {}", copy.display()), e))?;
    log_line(home, &format!("uninstall handed over to {}", copy.display()));
    Command::new(&copy)
        .args(raw_args)
        .arg(RELAUNCHED_FLAG)
        .current_dir(temp_dir)
        .spawn()
        .map_err(|e| InstallError::io(format!("starting {}", copy.display()), e))?;
    Ok(())
}

pub fn is_uninstall_temp_file_name(name: &str) -> bool {
    name.strip_prefix("BetterRecall-uninstall-")
        .and_then(|rest| rest.strip_suffix(".exe"))
        .is_some_and(|pid_str| !pid_str.is_empty() && pid_str.chars().all(|c| c.is_ascii_digit()))
}

pub fn sweep_stale_uninstall_temp(temp_dir: &Path, current_exe: &Path) {
    let Ok(entries) = fs::read_dir(temp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && is_uninstall_temp_file_name(name)
            && path != current_exe
        {
            let _ = fs::remove_file(&path);
        }
    }
}

fn schedule_self_delete(temp_dir: &Path) {
    let Ok(me) = std::env::current_exe() else {
        return;
    };
    let Some(file_name) = me.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if !is_uninstall_temp_file_name(file_name) {
        return;
    }
    let is_in_temp = me.parent().is_some_and(|p| {
        p == temp_dir || std::env::var_os("TEMP").map(PathBuf::from).as_deref() == Some(p)
    });
    if !is_in_temp {
        return;
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let raw_args = format!("/d /c ping -n 3 127.0.0.1 >nul & del /f /q \"{}\"", me.display());
    let _ = Command::new("cmd.exe")
        .raw_arg(raw_args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub(crate) fn show_message(text: &str, style: MESSAGEBOX_STYLE) {
    let title: Vec<u16> = OsString::from(strings::window_title())
        .encode_wide()
        .chain(Some(0))
        .collect();
    let body: Vec<u16> = OsString::from(text).encode_wide().chain(Some(0)).collect();
    // SAFETY: body and title are NUL-terminated UTF-16 buffers alive across the synchronous MessageBoxW call.
    unsafe {
        let _ = MessageBoxW(
            Some(HWND::default()),
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            style,
        );
    }
}
