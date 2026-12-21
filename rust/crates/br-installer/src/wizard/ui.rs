// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Win32 Aero Wizard (`PropertySheetW` with `PSH_WIZARD | PSH_AEROWIZARD`).

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use br_contracts::Edition;
use br_contracts::edition::{InstallChoice, install_choice};
use br_fetch::Catalog;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    BST_CHECKED, BST_UNCHECKED, ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
    InitCommonControlsEx, NMHDR, PBM_SETMARQUEE, PBM_SETPOS, PBM_SETRANGE32, PBS_MARQUEE,
    PROPSHEETHEADERW_V2, PROPSHEETHEADERW_V2_0, PROPSHEETHEADERW_V2_2, PROPSHEETPAGEW,
    PROPSHEETPAGEW_0, PSH_AEROWIZARD, PSH_NOAPPLYNOW, PSH_PROPSHEETPAGE, PSH_USEICONID,
    PSH_WIZARD, PSM_SETBUTTONTEXTW, PSM_SETCURSELID, PSM_SETHEADERTITLEW, PSM_SETWIZBUTTONS,
    PSN_KILLACTIVE, PSN_QUERYCANCEL, PSN_SETACTIVE, PSP_DEFAULT, PSP_USEHEADERTITLE, PSWIZB_BACK, PSWIZB_FINISH,
    PSWIZB_NEXT, PropertySheetW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, MB_ICONERROR, MB_OK, BM_SETCHECK, BN_CLICKED, DWLP_MSGRESULT, GWL_STYLE, GetDlgItem, GetParent,
    GetWindowLongPtrW, GetWindowLongW, PostMessageW, SW_HIDE, SW_SHOW, SendMessageW,
    SetDlgItemTextW, SetWindowLongPtrW, SetWindowLongW, ShowWindow, WINDOW_LONG_PTR_INDEX, WM_APP,
    WM_COMMAND, WM_DRAWITEM, WM_INITDIALOG, WM_NOTIFY, WM_TIMER, SetTimer, KillTimer, GA_ROOT,
    GetAncestor,
};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::core::PCWSTR;

use crate::cli::{Action, CliArgs, load_dev_catalog};
use crate::ctx::Ctx;
use crate::edition::{
    effective_build, installed_edition, resolve_edition, unsupported_windows_message,
};
use crate::error::{InstallError, exit_code};
use crate::extract::{available_disk_space, read_install_marker};
use crate::hwcheck;
use crate::log::log_line;
use crate::install::{
    InstallOpts, ModelMode, ModelsResult, ModifyOpts, Outcome, UninstallOpts,
    effective_model_mode, install_with_progress, modify_with_progress, preselected_model_mode,
    full_only_to_remove_on_modify, resolve_models_dir, uninstall_with_progress,
};
use crate::payload::read_license_text;
use crate::progress::{CancelGate, Press, Progress, Step};
use crate::strings;
use crate::wizard::ids::{
    IDC_FINISH_DETAIL, IDC_FINISH_SUMMARY, IDC_LICENCE_ACCEPT, IDC_LICENCE_EDIT,
    IDC_LICENCE_THIRD_PARTY, IDC_LICENCE_WELCOME, IDC_MODELS_FULL, IDC_MODELS_FULL_DESC,
    IDC_MODELS_LATER, IDC_MODELS_LATER_DESC, IDC_MODELS_MINIMAL, IDC_MODELS_MINIMAL_DESC,
    IDC_MODELS_NOTE, IDC_PROGRESS_BAR, IDC_PROGRESS_DETAIL, IDC_PROGRESS_STATUS,
    IDC_READY_DATA_LABEL, IDC_READY_DATA_PATH, IDC_READY_DOWNLOAD_INFO, IDC_READY_INSTALL_LABEL,
    IDC_READY_INSTALL_PATH, IDC_READY_MODELS_LABEL, IDC_READY_MODELS_PATH, IDC_READY_START_CHECK,
    IDC_SYSCHECK_EDITION_NOTE, IDC_SYSCHECK_FULL, IDC_SYSCHECK_FULL_DESC, IDC_SYSCHECK_INTRO,
    IDC_SYSCHECK_LIST, IDC_SYSCHECK_LITE, IDC_SYSCHECK_LITE_DESC, IDC_SYSCHECK_NOTE,
    IDC_UNINSTALL_DELETE, IDC_UNINSTALL_KEEP, IDC_UNINSTALL_KEEP_MODELS,
    IDC_UNINSTALL_UNDERSTAND, IDC_UNINSTALL_WARNING,
    IDC_TOUR_IMAGE, IDD_FINISH, IDI_APP_ICON,
};
use crate::wizard::model::{
    FinishMessage, PageId, PlannedSelections, WizardButtons, WizardInit, WizardModel,
    edition_from_radio,
    format_finish_error, format_finish_outcome, lite_model_mode_from_radio, model_mode_from_radio,
    models_radio_for, pages_for, pages_for_upgrade, radio_from_edition, scale_progress, show_system_check,
};

const WM_APP_STEP: u32 = WM_APP + 1;
const WM_APP_BYTES: u32 = WM_APP + 2;
const WM_APP_DONE: u32 = WM_APP + 3;
const WM_APP_FINISH_BUTTON: u32 = WM_APP + 4;

const DWLP_MSGRESULT_IDX: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(DWLP_MSGRESULT as i32);
const DWLP_USER_IDX: WINDOW_LONG_PTR_INDEX =
    WINDOW_LONG_PTR_INDEX((std::mem::size_of::<isize>() * 2) as i32);

struct WizardState {
    ctx: Ctx,
    exe: PathBuf,
    allow_downgrade: bool,
    licence_text: String,
    catalog: Option<Catalog>,
    dev_catalog: Option<Catalog>,
    planned: PlannedSelections,
    model: WizardModel,
    gate: Arc<CancelGate>,
    bytes_done: Arc<AtomicU64>,
    bytes_total: Arc<AtomicU64>,
    download_start: Option<Instant>,
    worker_started: bool,
    worker_handle: Option<JoinHandle<()>>,
    finish_message: Option<FinishMessage>,
    exit_code: i32,
    hw_lines: String,
    windows_build: u32,
    page_count: usize,
    installed_version: Option<String>,
    incoming_version: Option<String>,
    speed: Arc<std::sync::Mutex<Option<hwcheck::SpeedCheck>>>,
    tour: Option<crate::wizard::tour_player::TourPlayer>,
}

impl WizardState {
    fn planned_for(&self) -> Option<&br_fetch::Selection> {
        self.planned.for_edition(self.model.edition)
    }
}

const TOUR_TIMER: usize = 0x7001;

struct WizardProgress {
    hwnd: isize,
    gate: Arc<CancelGate>,
    bytes_done: Arc<AtomicU64>,
    bytes_total: Arc<AtomicU64>,
    speed: Arc<std::sync::Mutex<Option<hwcheck::SpeedCheck>>>,
    last_pos: AtomicU64,
}

impl Progress for WizardProgress {
    fn speed_checked(&self, check: &hwcheck::SpeedCheck) {
        if let Ok(mut s) = self.speed.lock() {
            *s = Some(check.clone());
        }
    }

    fn step(&self, step: Step) {
        self.gate.on_step(step);
        let hwnd = HWND(self.hwnd as *mut c_void);
        // SAFETY: PostMessageW is thread-safe and ignores an already-destroyed HWND; step is passed as a plain integer.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_STEP, WPARAM(step as usize), LPARAM(0));
        }
    }

    fn bytes(&self, done: u64, total: u64) {
        self.bytes_done.store(done, Ordering::Relaxed);
        self.bytes_total.store(total, Ordering::Relaxed);
        let pos = scale_progress(done, total);
        if self.last_pos.swap(pos as u64, Ordering::Relaxed) == pos as u64 {
            return;
        }
        let hwnd = HWND(self.hwnd as *mut c_void);
        // SAFETY: PostMessageW is thread-safe and ignores an already-destroyed HWND; pos is passed as a plain integer.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_BYTES, WPARAM(pos as usize), LPARAM(0));
        }
    }

    fn cancelled(&self) -> bool {
        self.gate.cancelled()
    }

    fn commit(&self) -> bool {
        self.gate.commit()
    }

    fn stop_models_requested(&self) -> bool {
        self.gate.stop_models_requested()
    }
}

pub fn run_wizard(ctx: Ctx, args: CliArgs) -> i32 {
    let icc = INITCOMMONCONTROLSEX {
        dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
    };
    // SAFETY: icc.dwSize matches sizeof(INITCOMMONCONTROLSEX) and registers common controls before creating the wizard.
    unsafe {
        let _ = InitCommonControlsEx(&icc);
    }

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return exit_code::OTHER,
    };

    let (licence_found, licence_text) = if args.action == Action::Install {
        match read_license_text(&exe) {
            Ok(Some(text)) => (true, text),
            Ok(None) | Err(_) => (false, strings::LICENCE_MISSING.to_string()),
        }
    } else {
        (true, String::new())
    };

    let dev_catalog = load_dev_catalog(&args).ok().flatten();
    let catalog = dev_catalog.clone().or_else(|| Catalog::embedded().ok());

    let existing_model_mode = match args.action {
        Action::Modify => Some(effective_model_mode(&ctx, catalog.as_ref())),
        Action::Install => preselected_model_mode(&ctx, catalog.as_ref()),
        Action::Uninstall => None,
    };
    let probed = (args.action != Action::Uninstall).then(hwcheck::probe);
    let (hw_lines, hardware_warns) = match (&probed, args.action) {
        (Some(hw), Action::Install) => {
            let verdict = hwcheck::evaluate(hw);
            log_line(&ctx.home, &verdict.log_line(hw));
            (strings::hw_issue_lines(&verdict.issues), verdict.is_weak())
        }
        _ => (String::new(), false),
    };
    let planned = probed
        .as_ref()
        .map(|hw| {
            let models_dir = crate::install::resolve_models_dir(&ctx.home);
            let profile = hwcheck::hardware_profile(hw, hwcheck::intel_cpu());
            PlannedSelections::build(|lite| {
                crate::install::planned_selection(
                    &models_dir,
                    &profile,
                    &ctx.home,
                    lite,
                    catalog.as_ref(),
                )
            })
        })
        .unwrap_or_default();

    let windows_build = effective_build(args.dev_windows_build);
    let installed_version = read_install_marker(&ctx.install_dir).map(|m| m.version);
    let fresh_install = installed_version.is_none()
        && crate::edition::kept_data_edition(&ctx).is_none();
    let incoming_version = (args.action == Action::Install)
        .then(|| {
            crate::payload::read_trailer(&exe)
                .and_then(|t| crate::payload::read_setup_manifest(&exe, &t))
                .ok()
                .map(|m| m.version)
        })
        .flatten();
    if args.action == Action::Install
        && !args.allow_downgrade
        && let (Some(installed), Some(incoming)) = (&installed_version, &incoming_version)
        && crate::install::compare_versions(incoming, installed) == std::cmp::Ordering::Less
    {
        log_line(
            &ctx.home,
            &format!("downgrade refused: installed={installed} incoming={incoming}"),
        );
        crate::cli::show_message(
            &strings::downgrade_refused(installed, incoming),
            MB_OK | MB_ICONERROR,
        );
        return exit_code::DOWNGRADE;
    }
    let choice = install_choice(windows_build);
    if args.action == Action::Install
        && choice != InstallChoice::Refuse
        && let Err(e) = resolve_edition(windows_build, args.edition, fresh_install, hardware_warns)
    {
        log_line(
            &ctx.home,
            &format!("install refused (exit {}): {e}", e.exit_code()),
        );
        crate::cli::show_message(&e.to_string(), MB_OK | MB_ICONERROR);
        return e.exit_code();
    }
    if args.action == Action::Install && choice == InstallChoice::Refuse {
        log_line(
            &ctx.home,
            &format!(
                "install refused: {}",
                unsupported_windows_message(windows_build)
            ),
        );
    }

    let model = WizardModel::new(WizardInit {
        action: args.action,
        existing_model_mode,
        cli_model_mode: args.model_mode,
        cli_delete_data: args.delete_data,
        cli_keep_models: args.keep_models,
        cli_no_run: args.no_run || !ctx.start_after,
        licence_found,
        fresh_install,
        windows_build,
        hardware_warns,
        installed_edition: installed_edition(&ctx),
        cli_edition: args.edition,
        upgrade_detected: match (&installed_version, &incoming_version) {
            (Some(installed), Some(incoming)) => {
                crate::install::compare_versions(incoming, installed)
                    == std::cmp::Ordering::Greater
            }
            _ => false,
        },
    });
    let upgrade = model.upgrade;
    let page_ids = if upgrade {
        pages_for_upgrade()
    } else {
        pages_for(
            args.action,
            show_system_check(args.action, fresh_install, hardware_warns, choice),
        )
    };

    let mut state = Box::new(WizardState {
        ctx,
        exe,
        allow_downgrade: args.allow_downgrade,
        licence_text,
        catalog,
        dev_catalog,
        planned,
        model,
        gate: Arc::new(CancelGate::new()),
        bytes_done: Arc::new(AtomicU64::new(0)),
        bytes_total: Arc::new(AtomicU64::new(0)),
        download_start: None,
        worker_started: false,
        worker_handle: None,
        finish_message: None,
        exit_code: exit_code::CANCELLED,
        hw_lines,
        windows_build,
        page_count: page_ids.len(),
        installed_version,
        incoming_version,
        speed: Arc::new(std::sync::Mutex::new(None)),
        tour: None,
    });

    // SAFETY: passing None to GetModuleHandleW returns the current process HMODULE.
    let hinstance = match unsafe { GetModuleHandleW(None) } {
        Ok(m) => HINSTANCE::from(m),
        Err(_) => return exit_code::OTHER,
    };

    let header_wides: Vec<Vec<u16>> = page_ids
        .iter()
        .map(|p| to_wide_nul(p.header_for(args.action, upgrade)))
        .collect();
    let state_ptr = (&mut *state as *mut WizardState) as isize;

    let mut pages: Vec<PROPSHEETPAGEW> = page_ids
        .iter()
        .zip(header_wides.iter())
        .map(|(page_id, title_w)| PROPSHEETPAGEW {
            dwSize: std::mem::size_of::<PROPSHEETPAGEW>() as u32,
            dwFlags: PSP_DEFAULT | PSP_USEHEADERTITLE,
            hInstance: hinstance,
            Anonymous1: PROPSHEETPAGEW_0 {
                pszTemplate: make_int_resource(page_id.dialog_id()),
            },
            pfnDlgProc: Some(page_proc_for(*page_id)),
            lParam: LPARAM(state_ptr),
            pszHeaderTitle: PCWSTR(title_w.as_ptr()),
            ..Default::default()
        })
        .collect();

    let caption_w = to_wide_nul(strings::WINDOW_TITLE);
    let mut psh = PROPSHEETHEADERW_V2 {
        dwSize: std::mem::size_of::<PROPSHEETHEADERW_V2>() as u32,
        dwFlags: PSH_WIZARD
            | PSH_AEROWIZARD
            | PSH_PROPSHEETPAGE
            | PSH_USEICONID
            | PSH_NOAPPLYNOW,
        hwndParent: HWND::default(),
        hInstance: hinstance,
        Anonymous1: PROPSHEETHEADERW_V2_0 {
            pszIcon: make_int_resource(IDI_APP_ICON),
        },
        pszCaption: PCWSTR(caption_w.as_ptr()),
        nPages: pages.len() as u32,
        Anonymous3: PROPSHEETHEADERW_V2_2 {
            ppsp: pages.as_mut_ptr(),
        },
        ..Default::default()
    };

    crate::wizard::dark::init(windows_build);
    // SAFETY: psh, pages, header_wides, caption_w, and boxed state stay alive for the entire modal PropertySheetW call.
    unsafe {
        let _ = PropertySheetW(&mut psh);
    }

    if let Some(handle) = state.worker_handle.take() {
        let _ = handle.join();
    }

    state.exit_code
}

type DlgProcFn = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> isize;

fn page_proc_for(page: PageId) -> DlgProcFn {
    match page {
        PageId::Licence => licence_proc,
        PageId::SystemCheck => syscheck_proc,
        PageId::Models => models_proc,
        PageId::Ready => ready_proc,
        PageId::UninstallConfirm => uninstall_confirm_proc,
        PageId::Progress => progress_proc,
        PageId::Finish => finish_proc,
    }
}

unsafe extern "system" fn licence_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if let Some(r) = crate::wizard::dark::page_message(hwnd, msg, wparam, lparam) {
        return r;
    }
    if msg == WM_INITDIALOG {
        crate::wizard::dark::page_init(hwnd);
    }
    match msg {
        WM_INITDIALOG => {
            // SAFETY: Win32 passes the PROPSHEETPAGEW pointer in lparam on WM_INITDIALOG, pointing to the live WizardState.
            let Some(state) = (unsafe { init_page_state(hwnd, lparam) }) else {
                return 0;
            };
            set_item_text(hwnd, IDC_LICENCE_WELCOME, strings::LICENCE_WELCOME);
            set_item_text(hwnd, IDC_LICENCE_EDIT, &state.licence_text);
            set_item_text(hwnd, IDC_LICENCE_THIRD_PARTY, strings::LICENCE_THIRD_PARTY);
            set_item_text(hwnd, IDC_LICENCE_ACCEPT, strings::LICENCE_ACCEPT);
            set_checked(hwnd, IDC_LICENCE_ACCEPT, state.model.licence_accepted);
            if !state.model.licence_found {
                enable_item(hwnd, IDC_LICENCE_ACCEPT, false);
            }
            1
        }
        WM_COMMAND => {
            let id = loword(wparam.0);
            let code = hiword(wparam.0);
            if id == IDC_LICENCE_ACCEPT && code == BN_CLICKED as u16 {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    state.model.licence_accepted = is_checked(hwnd, IDC_LICENCE_ACCEPT);
                    apply_buttons(hwnd, state.model.buttons_for(PageId::Licence));
                }
                return 1;
            }
            0
        }
        WM_NOTIFY => {
            if notify_code(lparam) == PSN_SETACTIVE {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    apply_buttons(hwnd, state.model.buttons_for(PageId::Licence));
                }
                clear_selection_later(hwnd, &[IDC_LICENCE_EDIT]);
                return 1;
            }
            0
        }
        _ => 0,
    }
}

unsafe extern "system" fn syscheck_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if let Some(r) = crate::wizard::dark::page_message(hwnd, msg, wparam, lparam) {
        return r;
    }
    if msg == WM_INITDIALOG {
        crate::wizard::dark::page_init(hwnd);
    }
    match msg {
        WM_INITDIALOG => {
            // SAFETY: Win32 passes the PROPSHEETPAGEW pointer in lparam on WM_INITDIALOG, pointing to the live WizardState.
            let Some(state) = (unsafe { init_page_state(hwnd, lparam) }) else {
                return 0;
            };
            set_item_text(hwnd, IDC_SYSCHECK_FULL, strings::SYSCHECK_EDITION_FULL);
            set_item_text(
                hwnd,
                IDC_SYSCHECK_FULL_DESC,
                strings::SYSCHECK_EDITION_FULL_DESC,
            );
            set_item_text(hwnd, IDC_SYSCHECK_LITE, strings::SYSCHECK_EDITION_LITE);
            set_item_text(
                hwnd,
                IDC_SYSCHECK_LITE_DESC,
                strings::SYSCHECK_EDITION_LITE_DESC,
            );
            enable_item(hwnd, IDC_SYSCHECK_FULL, state.model.full_edition_enabled());
            enable_item(hwnd, IDC_SYSCHECK_LITE, state.model.lite_edition_enabled());
            let note = if state.model.install_choice == InstallChoice::Refuse {
                unsupported_windows_message(state.windows_build)
            } else if state.model.edition_locked {
                strings::SYSCHECK_EDITION_KEPT.to_string()
            } else if state.model.install_choice == InstallChoice::LiteOnly {
                strings::SYSCHECK_FULL_NEEDS_WIN11.to_string()
            } else if state.model.upgrade {
                strings::UPGRADE_EDITION_NOTE.to_string()
            } else {
                String::new()
            };
            set_item_text(hwnd, IDC_SYSCHECK_EDITION_NOTE, &note);
            check_only_edition_radio(hwnd, state.model.edition);
            let warned = !state.hw_lines.is_empty();
            set_item_text(hwnd, IDC_SYSCHECK_LIST, &state.hw_lines);
            set_item_text(hwnd, IDC_SYSCHECK_NOTE, strings::SYSCHECK_NOTE);
            match (
                state.model.upgrade,
                &state.installed_version,
                &state.incoming_version,
            ) {
                (true, Some(installed), Some(incoming)) => {
                    let mut intro = strings::upgrade_versions(installed, incoming);
                    if warned {
                        intro.push_str("\r\n\r\n");
                        intro.push_str(strings::SYSCHECK_INTRO);
                    }
                    set_item_text(hwnd, IDC_SYSCHECK_INTRO, &intro);
                    show_item(hwnd, IDC_SYSCHECK_INTRO, true);
                }
                _ => {
                    set_item_text(hwnd, IDC_SYSCHECK_INTRO, strings::SYSCHECK_INTRO);
                    show_item(hwnd, IDC_SYSCHECK_INTRO, warned);
                }
            }
            for id in [IDC_SYSCHECK_LIST, IDC_SYSCHECK_NOTE] {
                show_item(hwnd, id, warned);
            }
            1
        }
        WM_COMMAND => {
            let id = loword(wparam.0);
            if hiword(wparam.0) == BN_CLICKED as u16
                && edition_from_radio(id).is_some()
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                && let Some(state) = (unsafe { page_state(hwnd) })
            {
                state.model.pick_edition(id);
                check_only_edition_radio(hwnd, state.model.edition);
                return 1;
            }
            0
        }
        WM_NOTIFY => {
            let code = notify_code(lparam);
            if code == PSN_SETACTIVE {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    apply_buttons(hwnd, state.model.buttons_for(PageId::SystemCheck));
                }
                return 1;
            }
            if code == PSN_KILLACTIVE
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                && let Some(state) = unsafe { page_state(hwnd) }
            {
                if let Some(id) = [IDC_SYSCHECK_FULL, IDC_SYSCHECK_LITE]
                    .into_iter()
                    .find(|&id| is_checked(hwnd, id))
                {
                    state.model.pick_edition(id);
                }
                return 0;
            }
            0
        }
        _ => 0,
    }
}

unsafe extern "system" fn models_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if let Some(r) = crate::wizard::dark::page_message(hwnd, msg, wparam, lparam) {
        return r;
    }
    if msg == WM_INITDIALOG {
        crate::wizard::dark::page_init(hwnd);
    }
    match msg {
        WM_INITDIALOG => {
            // SAFETY: Win32 passes the PROPSHEETPAGEW pointer in lparam on WM_INITDIALOG, pointing to the live WizardState.
            let Some(state) = (unsafe { init_page_state(hwnd, lparam) }) else {
                return 0;
            };
            label_models_page(hwnd, state);
            1
        }
        WM_COMMAND => {
            let id = loword(wparam.0);
            let code = hiword(wparam.0);
            if code == BN_CLICKED as u16
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                && let Some(state) = (unsafe { page_state(hwnd) })
                && let Some(mode) = models_radio_mode(id, state)
            {
                state.model.model_mode = mode;
                check_only_model_radio(hwnd, mode, state.model.edition);
                update_models_note(hwnd, state);
                return 1;
            }
            0
        }
        WM_NOTIFY => {
            let code = notify_code(lparam);
            if code == PSN_SETACTIVE {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    label_models_page(hwnd, state);
                    apply_buttons(hwnd, state.model.buttons_for(PageId::Models));
                }
                return 1;
            }
            if code == PSN_KILLACTIVE
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                && let Some(state) = unsafe { page_state(hwnd) }
            {
                if let Some(mode) = [IDC_MODELS_FULL, IDC_MODELS_MINIMAL, IDC_MODELS_LATER]
                    .into_iter()
                    .filter(|&id| is_checked(hwnd, id))
                    .find_map(|id| models_radio_mode(id, state))
                {
                    state.model.model_mode = mode;
                }
                return 0;
            }
            0
        }
        _ => 0,
    }
}

unsafe extern "system" fn ready_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if let Some(r) = crate::wizard::dark::page_message(hwnd, msg, wparam, lparam) {
        return r;
    }
    if msg == WM_INITDIALOG {
        crate::wizard::dark::page_init(hwnd);
    }
    match msg {
        WM_INITDIALOG => {
            // SAFETY: Win32 passes the PROPSHEETPAGEW pointer in lparam on WM_INITDIALOG, pointing to the live WizardState.
            let Some(state) = (unsafe { init_page_state(hwnd, lparam) }) else {
                return 0;
            };
            set_item_text(hwnd, IDC_READY_INSTALL_LABEL, strings::READY_INSTALL_LABEL);
            set_item_text(
                hwnd,
                IDC_READY_INSTALL_PATH,
                &state.ctx.install_dir.to_string_lossy(),
            );
            set_item_text(hwnd, IDC_READY_DATA_LABEL, strings::READY_DATA_LABEL);
            set_item_text(hwnd, IDC_READY_DATA_PATH, &state.ctx.home.to_string_lossy());
            set_item_text(hwnd, IDC_READY_MODELS_LABEL, strings::READY_MODELS_LABEL);
            let models_dir = resolve_models_dir(&state.ctx.home);
            set_item_text(hwnd, IDC_READY_MODELS_PATH, &models_dir.to_string_lossy());
            set_item_text(hwnd, IDC_READY_DOWNLOAD_INFO, &ready_summary(state));
            set_item_text(hwnd, IDC_READY_START_CHECK, strings::READY_START_CHECK);
            set_checked(hwnd, IDC_READY_START_CHECK, state.model.start_after);
            1
        }
        WM_COMMAND => {
            let id = loword(wparam.0);
            let code = hiword(wparam.0);
            if id == IDC_READY_START_CHECK && code == BN_CLICKED as u16 {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    state.model.start_after = is_checked(hwnd, IDC_READY_START_CHECK);
                }
                return 1;
            }
            0
        }
        WM_NOTIFY => {
            if notify_code(lparam) == PSN_SETACTIVE {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    set_item_text(hwnd, IDC_READY_DOWNLOAD_INFO, &ready_summary(state));
                    apply_buttons(hwnd, state.model.buttons_for(PageId::Ready));
                }
                clear_selection_later(
                    hwnd,
                    &[IDC_READY_INSTALL_PATH, IDC_READY_DATA_PATH, IDC_READY_MODELS_PATH],
                );
                return 1;
            }
            0
        }
        _ => 0,
    }
}

unsafe extern "system" fn uninstall_confirm_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if let Some(r) = crate::wizard::dark::page_message(hwnd, msg, wparam, lparam) {
        return r;
    }
    if msg == WM_INITDIALOG {
        crate::wizard::dark::page_init(hwnd);
    }
    match msg {
        WM_INITDIALOG => {
            // SAFETY: Win32 passes the PROPSHEETPAGEW pointer in lparam on WM_INITDIALOG, pointing to the live WizardState.
            let Some(state) = (unsafe { init_page_state(hwnd, lparam) }) else {
                return 0;
            };
            let keep_label = strings::uninstall_keep_label(&state.ctx.home);
            set_item_text(hwnd, IDC_UNINSTALL_KEEP, &keep_label);
            set_item_text(
                hwnd,
                IDC_UNINSTALL_KEEP_MODELS,
                strings::UNINSTALL_KEEP_MODELS,
            );
            set_item_text(hwnd, IDC_UNINSTALL_DELETE, strings::UNINSTALL_DELETE);
            set_delete_warning_text(hwnd, state.model.keep_models);
            set_item_text(
                hwnd,
                IDC_UNINSTALL_UNDERSTAND,
                strings::UNINSTALL_UNDERSTAND,
            );

            let m = &state.model;
            set_checked(hwnd, IDC_UNINSTALL_KEEP, !m.delete_data);
            set_checked(
                hwnd,
                IDC_UNINSTALL_KEEP_MODELS,
                m.delete_data && m.keep_models,
            );
            set_checked(hwnd, IDC_UNINSTALL_DELETE, m.delete_data && !m.keep_models);
            set_checked(hwnd, IDC_UNINSTALL_UNDERSTAND, state.model.delete_understood);
            sync_delete_warning_visibility(hwnd, state.model.show_delete_warning());
            1
        }
        WM_COMMAND => {
            let id = loword(wparam.0);
            let code = hiword(wparam.0);
            if code == BN_CLICKED as u16
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                && let Some(state) = (unsafe { page_state(hwnd) })
            {
                match id {
                    IDC_UNINSTALL_KEEP => {
                        state.model.delete_data = false;
                        state.model.keep_models = false;
                        sync_delete_warning_visibility(hwnd, false);
                        apply_buttons(hwnd, state.model.buttons_for(PageId::UninstallConfirm));
                        return 1;
                    }
                    IDC_UNINSTALL_KEEP_MODELS | IDC_UNINSTALL_DELETE => {
                        let keep_models = id == IDC_UNINSTALL_KEEP_MODELS;
                        state.model.delete_data = true;
                        state.model.keep_models = keep_models;
                        set_delete_warning_text(hwnd, keep_models);
                        sync_delete_warning_visibility(hwnd, true);
                        apply_buttons(hwnd, state.model.buttons_for(PageId::UninstallConfirm));
                        return 1;
                    }
                    IDC_UNINSTALL_UNDERSTAND => {
                        state.model.delete_understood = is_checked(hwnd, IDC_UNINSTALL_UNDERSTAND);
                        apply_buttons(hwnd, state.model.buttons_for(PageId::UninstallConfirm));
                        return 1;
                    }
                    _ => {}
                }
            }
            0
        }
        WM_NOTIFY => {
            if notify_code(lparam) == PSN_SETACTIVE {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    apply_buttons(hwnd, state.model.buttons_for(PageId::UninstallConfirm));
                }
                return 1;
            }
            0
        }
        _ => 0,
    }
}

unsafe extern "system" fn progress_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if let Some(r) = crate::wizard::dark::page_message(hwnd, msg, wparam, lparam) {
        return r;
    }
    if msg == WM_INITDIALOG {
        crate::wizard::dark::page_init(hwnd);
    }
    match msg {
        WM_INITDIALOG => {
            // SAFETY: Win32 passes the PROPSHEETPAGEW pointer in lparam on WM_INITDIALOG, pointing to the live WizardState.
            let Some(_) = (unsafe { init_page_state(hwnd, lparam) }) else {
                return 0;
            };
            // SAFETY: hwnd is the live Progress dialog HWND on the UI thread.
            if let Ok(bar) = unsafe { GetDlgItem(Some(hwnd), i32::from(IDC_PROGRESS_BAR)) } {
                // SAFETY: bar is a valid progress-bar control HWND returned by GetDlgItem above.
                unsafe {
                    SendMessageW(
                        bar,
                        PBM_SETRANGE32,
                        Some(WPARAM(0)),
                        Some(LPARAM(1000)),
                    );
                }
            }
            1
        }
        WM_NOTIFY => {
            let code = notify_code(lparam);
            if code == PSN_SETACTIVE {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    apply_buttons(hwnd, state.model.buttons_for(PageId::Progress));
                    if !state.worker_started {
                        state.worker_started = true;
                        set_progress_marquee(hwnd, true);
                        spawn_worker(hwnd, state);
                    }
                }
                return 1;
            }
            if code == PSN_QUERYCANCEL {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    if state.model.can_cancel() {
                        // LOCK: CancelGate atomically coordinates UI cancel clicks against the worker's point-of-no-return commit.
                        let label = match state.gate.press() {
                            Press::StopDownload
                                if state.model.current_step == Some(Step::CheckingSpeed) =>
                            {
                                Some(strings::PROGRESS_SKIPPING_CHECK)
                            }
                            Press::StopDownload => Some(strings::PROGRESS_STOPPING_DOWNLOAD),
                            Press::Cancel => Some(strings::PROGRESS_CANCELLING),
                            Press::Ignored => None,
                        };
                        if let Some(label) = label {
                            set_item_text(hwnd, IDC_PROGRESS_STATUS, label);
                            set_sheet_cancel(hwnd, false, true);
                        }
                    }
                    // SAFETY: hwnd is the live dialog page; DWLP_MSGRESULT = 1 keeps the sheet open while cancellation completes.
                    unsafe {
                        SetWindowLongPtrW(hwnd, DWLP_MSGRESULT_IDX, 1);
                    }
                    return 1;
                }
                return 0;
            }
            0
        }
        WM_TIMER if wparam.0 == TOUR_TIMER => {
            // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
            if let Some(state) = unsafe { page_state(hwnd) }
                && let Some(tour) = state.tour.as_mut()
            {
                tour.on_timer(hwnd);
            }
            1
        }
        WM_DRAWITEM if wparam.0 == usize::from(IDC_TOUR_IMAGE) => {
            // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
            if let Some(state) = unsafe { page_state(hwnd) }
                && let Some(tour) = state.tour.as_ref()
            {
                // SAFETY: Win32 passes a valid pointer to DRAWITEMSTRUCT in lparam for WM_DRAWITEM.
                tour.draw(unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) });
            }
            1
        }
        WM_APP_STEP => {
            if let Some(step) = Step::from_u32(wparam.0 as u32)
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                && let Some(state) = (unsafe { page_state(hwnd) })
            {
                state.model.on_step(step);
                if step == Step::DownloadingModels {
                    if state.tour.is_none() {
                        state.tour = crate::wizard::tour_player::TourPlayer::load(&state.exe);
                    }
                    if let Some(tour) = state.tour.as_mut() {
                        tour.show(hwnd, true);
                        // SAFETY: hwnd is the live Progress dialog HWND on the UI thread and TOUR_TIMER is a unique timer ID.
                        unsafe {
                            SetTimer(
                                Some(hwnd),
                                TOUR_TIMER,
                                crate::wizard::tour::FRAME_MS,
                                None,
                            );
                        }
                    }
                } else if let Some(tour) = state.tour.as_mut() {
                    // SAFETY: hwnd is the live Progress dialog HWND and TOUR_TIMER was started on this window.
                    let _ = unsafe { KillTimer(Some(hwnd), TOUR_TIMER) };
                    tour.show(hwnd, false);
                }
                set_item_text(hwnd, IDC_PROGRESS_STATUS, strings::step_label(step));
                if step == Step::DownloadingModels {
                    state.download_start = Some(Instant::now());
                    set_progress_marquee(hwnd, false);
                } else if step == Step::Extracting {
                    state.download_start = None;
                    set_item_text(hwnd, IDC_PROGRESS_DETAIL, "");
                    set_progress_marquee(hwnd, false);
                } else if step != Step::Done {
                    state.download_start = None;
                    set_item_text(hwnd, IDC_PROGRESS_DETAIL, "");
                    set_progress_marquee(hwnd, true);
                } else {
                    set_item_text(hwnd, IDC_PROGRESS_DETAIL, "");
                }
                apply_buttons(hwnd, state.model.buttons_for(PageId::Progress));
                if state.gate.cancelled() && step != Step::Done {
                    set_item_text(hwnd, IDC_PROGRESS_STATUS, strings::PROGRESS_CANCELLING);
                    set_sheet_cancel(hwnd, false, true);
                }
            }
            1
        }
        WM_APP_BYTES => {
            set_progress_marquee(hwnd, false);
            // SAFETY: hwnd is the live Progress dialog HWND on the UI thread.
            if let Ok(bar) = unsafe { GetDlgItem(Some(hwnd), i32::from(IDC_PROGRESS_BAR)) } {
                // SAFETY: bar is a valid progress-bar control HWND returned by GetDlgItem above.
                unsafe {
                    SendMessageW(bar, PBM_SETPOS, Some(WPARAM(wparam.0)), Some(LPARAM(0)));
                }
            }
            // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
            if let Some(state) = unsafe { page_state(hwnd) }
                && state.model.current_step == Some(Step::DownloadingModels)
            {
                let done = state.bytes_done.load(Ordering::Relaxed);
                let total = state.bytes_total.load(Ordering::Relaxed);
                let elapsed = state
                    .download_start
                    .map_or_else(std::time::Duration::default, |t| t.elapsed());
                let detail = strings::format_download_progress(done, total, elapsed);
                set_item_text(hwnd, IDC_PROGRESS_DETAIL, &detail);
            }
            1
        }
        WM_APP_DONE => {
            // SAFETY: lparam carries the raw pointer allocated via Box::into_raw in spawn_worker and posted exactly once to WM_APP_DONE.
            let boxed = unsafe { Box::from_raw(lparam.0 as *mut Result<Outcome, InstallError>) };
            // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
            if let Some(state) = unsafe { page_state(hwnd) } {
                state.model.work_done = true;
                match *boxed {
                    Ok(ref outcome) => {
                        state.exit_code = match outcome {
                            Outcome::Installed {
                                models: ModelsResult::Failed(_),
                                ..
                            }
                            | Outcome::Modified {
                                models: ModelsResult::Failed(_),
                                ..
                            } => exit_code::MODELS,
                            _ => exit_code::OK,
                        };
                        let mut msg = format_finish_outcome(state.model.action, outcome);
                        if let Outcome::Installed { version, .. } = outcome
                            && state.model.edition == Edition::Lite
                        {
                            msg.summary = strings::finish_installed_as(
                                Edition::Lite.product_name(),
                                version,
                            );
                        }
                        if let Some(check) = state.speed.lock().ok().and_then(|s| s.clone())
                            && check.weak
                        {
                            let note = strings::speed_weak_note(&check);
                            msg.detail = if msg.detail.is_empty() {
                                note
                            } else {
                                format!("{}\r\n\r\n{note}", msg.detail)
                            };
                        }
                        state.finish_message = Some(msg);
                    }
                    Err(ref err) => {
                        state.exit_code = err.exit_code();
                        state.finish_message = Some(format_finish_error(err));
                    }
                }
                // SAFETY: hwnd is the live Progress dialog HWND on the UI thread.
                if let Ok(sheet) = unsafe { GetParent(hwnd) } {
                    // SAFETY: sheet is the parent property-sheet HWND returned by GetParent above.
                    unsafe {
                        let _ = PostMessageW(
                            Some(sheet),
                            PSM_SETCURSELID,
                            WPARAM(0),
                            LPARAM(IDD_FINISH as isize),
                        );
                    }
                }
            }
            1
        }
        _ => 0,
    }
}

unsafe extern "system" fn finish_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if let Some(r) = crate::wizard::dark::page_message(hwnd, msg, wparam, lparam) {
        return r;
    }
    if msg == WM_INITDIALOG {
        crate::wizard::dark::page_init(hwnd);
    }
    match msg {
        WM_INITDIALOG => {
            // SAFETY: Win32 passes the PROPSHEETPAGEW pointer in lparam on WM_INITDIALOG, pointing to the live WizardState.
            let _ = unsafe { init_page_state(hwnd, lparam) };
            1
        }
        WM_NOTIFY => {
            let code = notify_code(lparam);
            if code == PSN_SETACTIVE {
                // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
                if let Some(state) = unsafe { page_state(hwnd) } {
                    if let Some(ref msg) = state.finish_message {
                        set_item_text(hwnd, IDC_FINISH_SUMMARY, &msg.summary);
                        set_item_text(hwnd, IDC_FINISH_DETAIL, &msg.detail);
                        let header = if state.model.upgrade
                            && msg.header == strings::FINISH_HEADER_INSTALL
                        {
                            strings::FINISH_HEADER_UPGRADE
                        } else {
                            msg.header
                        };
                        set_finish_header(hwnd, state.page_count, header);
                    }
                    apply_buttons(hwnd, state.model.buttons_for(PageId::Finish));
                }
                return 1;
            }
            0
        }
        WM_APP_FINISH_BUTTON => {
            let found = expose_finish_button(hwnd);
            // SAFETY: WizardState was stored in DWLP_USER during WM_INITDIALOG and lives on the UI thread for PropertySheetW.
            if let Some(state) = unsafe { page_state(hwnd) } {
                log_line(
                    &state.ctx.home,
                    &format!("wizard: Finish button found={found}"),
                );
                static LISTED: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if !found && !LISTED.swap(true, Ordering::Relaxed) {
                    // SAFETY: hwnd is the live Finish dialog HWND on the UI thread.
                    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
                    log_line(
                        &state.ctx.home,
                        &format!("wizard: buttons seen: {}", list_buttons(root).join(", ")),
                    );
                }
            }
            1
        }
        _ => 0,
    }
}

fn spawn_worker(hwnd: HWND, state: &mut WizardState) {
    let mut ctx = state.ctx.clone();
    ctx.start_after = state.ctx.start_after && state.model.start_after;
    let exe = state.exe.clone();
    let action = state.model.action;
    let allow_downgrade = state.allow_downgrade;
    let model_mode = state.model.model_mode;
    let edition = state.model.edition_for_install();
    let skip_model_download = upgrade_remaining_bytes(state) == Some(0);
    let delete_data = state.model.delete_data;
    let keep_models = delete_data && state.model.keep_models;
    let hwnd_raw = hwnd.0 as isize;
    let gate = Arc::clone(&state.gate);
    let bytes_done = Arc::clone(&state.bytes_done);
    let bytes_total = Arc::clone(&state.bytes_total);
    let speed = Arc::clone(&state.speed);
    let dev_catalog = state.dev_catalog.clone();

    let handle = thread::spawn(move || {
        let progress = WizardProgress {
            hwnd: hwnd_raw,
            gate,
            bytes_done,
            bytes_total,
            speed,
            last_pos: AtomicU64::new(u64::MAX),
        };
        let result = match action {
            Action::Install => install_with_progress(
                &ctx,
                &exe,
                &InstallOpts {
                    allow_downgrade,
                    model_mode,
                    skip_model_download,
                    edition,
                    catalog: dev_catalog,
                    trust_root: None,
                },
                available_disk_space,
                &progress,
            ),
            Action::Modify => modify_with_progress(
                &ctx,
                &ModifyOpts {
                    model_mode,
                    catalog: dev_catalog,
                    trust_root: None,
                },
                &progress,
            ),
            Action::Uninstall => uninstall_with_progress(
                &ctx,
                &UninstallOpts {
                    delete_data,
                    keep_models,
                    trust_root: None,
                },
                &progress,
            ),
        };
        let ptr = Box::into_raw(Box::new(result));
        let target = HWND(hwnd_raw as *mut c_void);
        // SAFETY: PostMessageW is thread-safe and transfers ownership of the boxed Result to WM_APP_DONE on the UI thread.
        unsafe {
            let _ = PostMessageW(Some(target), WM_APP_DONE, WPARAM(0), LPARAM(ptr as isize));
        }
    });
    state.worker_handle = Some(handle);
}

fn set_finish_header(hwnd: HWND, page_count: usize, header: &str) {
    // SAFETY: hwnd is a live dialog page HWND on the UI thread.
    let Ok(sheet) = (unsafe { GetParent(hwnd) }) else {
        return;
    };
    let page_index = page_count.saturating_sub(1);
    let wide = to_wide_nul(header);
    // SAFETY: sheet is the parent property-sheet HWND and wide is NUL-terminated UTF-16 alive across the synchronous SendMessageW call.
    unsafe {
        SendMessageW(
            sheet,
            PSM_SETHEADERTITLEW,
            Some(WPARAM(page_index)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }
    crate::wizard::dark::repaint_frame(hwnd);
}

fn apply_buttons(hwnd: HWND, buttons: WizardButtons) {
    // SAFETY: hwnd is a live dialog page HWND on the UI thread.
    let Ok(sheet) = (unsafe { GetParent(hwnd) }) else {
        return;
    };
    let mut flags = 0u32;
    if buttons.back {
        flags |= PSWIZB_BACK;
    }
    if buttons.next {
        flags |= PSWIZB_NEXT;
    }
    if buttons.finish {
        flags |= PSWIZB_FINISH;
    }
    let next_label = buttons.next_label.unwrap_or(strings::BTN_NEXT);
    let next_wide = to_wide_nul(next_label);
    // SAFETY: sheet and hwnd are live wizard HWNDs and next_wide stays alive across the synchronous SendMessageW call.
    unsafe {
        SendMessageW(
            sheet,
            PSM_SETBUTTONTEXTW,
            Some(WPARAM(PSWIZB_NEXT as usize)),
            Some(LPARAM(next_wide.as_ptr() as isize)),
        );
        let _ = PostMessageW(
            Some(sheet),
            PSM_SETWIZBUTTONS,
            WPARAM(0),
            LPARAM(flags as isize),
        );
        let (show, mask) = WizardModel::show_flags(&buttons);
        let _ = PostMessageW(
            Some(sheet),
            PSM_SHOWWIZBUTTONS,
            WPARAM(show as usize),
            LPARAM(mask as isize),
        );
        if buttons.finish {
            let _ = PostMessageW(Some(hwnd), WM_APP_FINISH_BUTTON, WPARAM(0), LPARAM(0));
        }
    }
    if buttons.finish {
        let finish_wide = to_wide_nul(strings::BTN_FINISH);
        // SAFETY: sheet is the live property-sheet HWND and finish_wide is NUL-terminated UTF-16 alive across SendMessageW.
        unsafe {
            SendMessageW(
                sheet,
                PSM_SETBUTTONTEXTW,
                Some(WPARAM(PSWIZB_FINISH as usize)),
                Some(LPARAM(finish_wide.as_ptr() as isize)),
            );
        }
    }
    let cancel_wide = to_wide_nul(buttons.cancel_label.unwrap_or(strings::BTN_CANCEL));
    // SAFETY: sheet is the live property-sheet HWND and cancel_wide is NUL-terminated UTF-16 alive across SendMessageW.
    unsafe {
        SendMessageW(
            sheet,
            PSM_SETBUTTONTEXTW,
            Some(WPARAM(PSWIZB_CANCEL_BTN)),
            Some(LPARAM(cancel_wide.as_ptr() as isize)),
        );
    }
    set_sheet_cancel(hwnd, buttons.cancel, !buttons.finish);
    crate::wizard::dark::repaint_frame(hwnd);
}

const PSWIZB_CANCEL_BTN: usize = 0x10;
const PSM_SHOWWIZBUTTONS: u32 = 0x0400 + 138;

fn find_finish_button(root: HWND) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, GetClassNameW, GetWindowTextW,
    };
    unsafe extern "system" fn visit(child: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let mut class = [0u16; 32];
        // SAFETY: child is a live child HWND from EnumChildWindows and class is a writable UTF-16 buffer.
        let n = unsafe { GetClassNameW(child, &mut class) }.max(0) as usize;
        let mut text = [0u16; 32];
        // SAFETY: child is a live child HWND from EnumChildWindows and text is a writable UTF-16 buffer.
        let t = unsafe { GetWindowTextW(child, &mut text) }.max(0) as usize;
        let label: String = String::from_utf16_lossy(&text[..t]).replace('&', "");
        if String::from_utf16_lossy(&class[..n]).eq_ignore_ascii_case("Button")
            && label == strings::BTN_FINISH
        {
            // SAFETY: lparam points to the live stack-allocated `found` isize in find_finish_button for this synchronous call.
            unsafe { *(lparam.0 as *mut isize) = child.0 as isize };
            return false.into();
        }
        true.into()
    }
    let mut found: isize = 0;
    // SAFETY: EnumChildWindows invokes visit synchronously on this thread while found remains alive on the stack.
    unsafe {
        let _ = EnumChildWindows(
            Some(root),
            Some(visit),
            LPARAM(&mut found as *mut isize as isize),
        );
    }
    (found != 0).then_some(HWND(found as *mut c_void))
}

fn list_buttons(root: HWND) -> Vec<String> {
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, GetClassNameW, GetWindowTextW,
    };
    unsafe extern "system" fn visit(child: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let mut class = [0u16; 64];
        // SAFETY: child is a live child HWND from EnumChildWindows and class is a writable UTF-16 buffer.
        let n = unsafe { GetClassNameW(child, &mut class) }.max(0) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        if class.to_ascii_lowercase().contains("button") {
            let mut text = [0u16; 64];
            // SAFETY: child is a live child HWND from EnumChildWindows and text is a writable UTF-16 buffer.
            let t = unsafe { GetWindowTextW(child, &mut text) }.max(0) as usize;
            let label = String::from_utf16_lossy(&text[..t]);
            // SAFETY: lparam points to the live stack-allocated Vec<String> in list_buttons for this synchronous call.
            let out = unsafe { &mut *(lparam.0 as *mut Vec<String>) };
            out.push(format!("{class} {label:?}"));
        }
        true.into()
    }
    let mut out: Vec<String> = Vec::new();
    // SAFETY: EnumChildWindows invokes visit synchronously on this thread while out remains alive on the stack.
    unsafe {
        let _ = EnumChildWindows(
            Some(root),
            Some(visit),
            LPARAM(&mut out as *mut Vec<String> as isize),
        );
    }
    out
}

fn expose_finish_button(page: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        DM_SETDEFID, GetDlgCtrlID, WM_NEXTDLGCTL, WS_TABSTOP,
    };
    // SAFETY: page is a live dialog page HWND on the UI thread.
    let Ok(sheet) = (unsafe { GetParent(page) }) else {
        return false;
    };
    // SAFETY: page is a live dialog page HWND on the UI thread.
    let root = unsafe { GetAncestor(page, GA_ROOT) };
    let Some(button) = find_finish_button(if root.0.is_null() { sheet } else { root }) else {
        return false;
    };
    // SAFETY: button and sheet are live HWNDs on the UI thread returned by find_finish_button and GetParent.
    unsafe {
        let _ = ShowWindow(button, SW_SHOW);
        let _ = EnableWindow(button, true);
        let style = GetWindowLongW(button, GWL_STYLE);
        let _ = SetWindowLongW(button, GWL_STYLE, style | WS_TABSTOP.0 as i32);
        let id = GetDlgCtrlID(button);
        if id != 0 {
            SendMessageW(
                sheet,
                DM_SETDEFID,
                Some(WPARAM(id as usize)),
                Some(LPARAM(0)),
            );
        }
        SendMessageW(
            sheet,
            WM_NEXTDLGCTL,
            Some(WPARAM(button.0 as usize)),
            Some(LPARAM(1)),
        );
    }
    true
}

fn set_sheet_cancel(hwnd: HWND, enabled: bool, visible: bool) {
    const PSM_ENABLEWIZBUTTONS: u32 = 0x0400 + 139;
    const PSWIZB_CANCEL: usize = 0x10;
    // SAFETY: hwnd is a live dialog page HWND on the UI thread.
    let Ok(sheet) = (unsafe { GetParent(hwnd) }) else {
        return;
    };
    // SAFETY: sheet is the live parent property-sheet HWND returned by GetParent above.
    unsafe {
        SendMessageW(
            sheet,
            PSM_SHOWWIZBUTTONS,
            Some(WPARAM(if visible { PSWIZB_CANCEL } else { 0 })),
            Some(LPARAM(PSWIZB_CANCEL as isize)),
        );
        SendMessageW(
            sheet,
            PSM_ENABLEWIZBUTTONS,
            Some(WPARAM(if enabled { PSWIZB_CANCEL } else { 0 })),
            Some(LPARAM(PSWIZB_CANCEL as isize)),
        );
    }
}

fn clear_selection_later(hwnd: HWND, ids: &[u16]) {
    const EM_SETSEL: u32 = 0x00B1;
    for &id in ids {
        // SAFETY: hwnd is a live dialog page HWND on the UI thread.
        if let Ok(edit) = unsafe { GetDlgItem(Some(hwnd), i32::from(id)) } {
            // SAFETY: edit is a valid child Edit control HWND returned by GetDlgItem above.
            unsafe {
                let _ = PostMessageW(Some(edit), EM_SETSEL, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn set_progress_marquee(hwnd: HWND, enabled: bool) {
    // SAFETY: hwnd is a live dialog page HWND on the UI thread.
    let Ok(bar) = (unsafe { GetDlgItem(Some(hwnd), i32::from(IDC_PROGRESS_BAR)) }) else {
        return;
    };
    // SAFETY: bar is a valid progress-bar control HWND returned by GetDlgItem above.
    unsafe {
        let style = GetWindowLongW(bar, GWL_STYLE) as u32;
        let new_style = if enabled {
            style | PBS_MARQUEE
        } else {
            style & !PBS_MARQUEE
        };
        if new_style != style {
            SetWindowLongW(bar, GWL_STYLE, new_style as i32);
        }
        SendMessageW(
            bar,
            PBM_SETMARQUEE,
            Some(WPARAM(usize::from(enabled))),
            Some(LPARAM(if enabled { 30 } else { 0 })),
        );
    }
}

fn set_delete_warning_text(hwnd: HWND, keep_models: bool) {
    let text = if keep_models {
        strings::UNINSTALL_WARNING_KEEP_MODELS
    } else {
        strings::UNINSTALL_WARNING
    };
    set_item_text(hwnd, IDC_UNINSTALL_WARNING, text);
}

fn sync_delete_warning_visibility(hwnd: HWND, visible: bool) {
    let cmd = if visible { SW_SHOW } else { SW_HIDE };
    for id in [IDC_UNINSTALL_WARNING, IDC_UNINSTALL_UNDERSTAND] {
        // SAFETY: hwnd is a live dialog page HWND on the UI thread.
        if let Ok(ctrl) = unsafe { GetDlgItem(Some(hwnd), i32::from(id)) } {
            // SAFETY: ctrl is a valid child control HWND returned by GetDlgItem above.
            unsafe {
                let _ = ShowWindow(ctrl, cmd);
            }
        }
    }
}

unsafe fn init_page_state<'a>(hwnd: HWND, lparam: LPARAM) -> Option<&'a mut WizardState> {
    let psp = lparam.0 as *const PROPSHEETPAGEW;
    if psp.is_null() {
        return None;
    }
    // SAFETY: caller guarantees lparam points to a valid PROPSHEETPAGEW from WM_INITDIALOG.
    let ptr = unsafe { (*psp).lParam.0 };
    // SAFETY: hwnd is the live dialog page HWND and DWLP_USER_IDX stores the WizardState pointer.
    unsafe {
        SetWindowLongPtrW(hwnd, DWLP_USER_IDX, ptr);
    }
    // SAFETY: ptr came from the boxed WizardState alive for PropertySheetW and accessed exclusively on the UI thread.
    unsafe { (ptr as *mut WizardState).as_mut() }
}

unsafe fn page_state<'a>(hwnd: HWND) -> Option<&'a mut WizardState> {
    // SAFETY: hwnd is a live wizard dialog page whose DWLP_USER_IDX was set by init_page_state.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, DWLP_USER_IDX) } as *mut WizardState;
    // SAFETY: ptr points to the boxed WizardState alive for PropertySheetW and accessed exclusively on the UI thread.
    unsafe { ptr.as_mut() }
}

fn notify_code(lparam: LPARAM) -> u32 {
    let hdr = lparam.0 as *const NMHDR;
    if hdr.is_null() {
        0
    } else {
        // SAFETY: Win32 passes a valid non-null NMHDR pointer in lparam for WM_NOTIFY.
        unsafe { (*hdr).code }
    }
}

fn set_item_text(hwnd: HWND, id: u16, text: &str) {
    let wide = to_wide_nul(text);
    // SAFETY: hwnd is a live dialog HWND and wide is NUL-terminated UTF-16 alive across the call.
    unsafe {
        let _ = SetDlgItemTextW(hwnd, i32::from(id), PCWSTR(wide.as_ptr()));
    }
}

fn check_only_model_radio(hwnd: HWND, mode: ModelMode, edition: Edition) {
    let on = models_radio_for(mode, edition);
    for id in [IDC_MODELS_FULL, IDC_MODELS_MINIMAL, IDC_MODELS_LATER] {
        set_checked(hwnd, id, id == on);
    }
}

fn check_only_edition_radio(hwnd: HWND, edition: Edition) {
    let on = radio_from_edition(edition);
    for id in [IDC_SYSCHECK_FULL, IDC_SYSCHECK_LITE] {
        set_checked(hwnd, id, id == on);
    }
}

fn models_radio_mode(id: u16, state: &WizardState) -> Option<ModelMode> {
    match state.model.edition {
        Edition::Lite => lite_model_mode_from_radio(id, state.model.model_mode),
        Edition::Full => model_mode_from_radio(id),
    }
}

fn label_models_page(hwnd: HWND, state: &WizardState) {
    let cat = state.catalog.as_ref();
    let planned = state.planned_for();
    let lite = state.model.edition == Edition::Lite;
    if lite {
        set_item_text(hwnd, IDC_MODELS_FULL, &strings::lite_models_radio_label(cat, planned));
        set_item_text(hwnd, IDC_MODELS_FULL_DESC, strings::LITE_MODELS_DESC);
    } else {
        let full_label = strings::model_mode_radio_label(ModelMode::Full, cat, planned);
        set_item_text(hwnd, IDC_MODELS_FULL, &full_label);
        set_item_text(
            hwnd,
            IDC_MODELS_FULL_DESC,
            strings::model_mode_description(ModelMode::Full),
        );
    }
    let minimal_label = strings::model_mode_radio_label(ModelMode::Minimal, cat, planned);
    set_item_text(hwnd, IDC_MODELS_MINIMAL, &minimal_label);
    set_item_text(
        hwnd,
        IDC_MODELS_MINIMAL_DESC,
        strings::model_mode_description(ModelMode::Minimal),
    );
    for id in [IDC_MODELS_MINIMAL, IDC_MODELS_MINIMAL_DESC] {
        show_item(hwnd, id, !lite);
    }
    restack_later_radio(hwnd, lite);
    let later_label = strings::model_mode_radio_label(ModelMode::Later, cat, planned);
    set_item_text(hwnd, IDC_MODELS_LATER, &later_label);
    set_item_text(
        hwnd,
        IDC_MODELS_LATER_DESC,
        strings::model_mode_description(ModelMode::Later),
    );
    check_only_model_radio(hwnd, state.model.model_mode, state.model.edition);
    update_models_note(hwnd, state);
}

fn upgrade_remaining_bytes(state: &WizardState) -> Option<u64> {
    if !state.model.upgrade {
        return None;
    }
    let set = crate::edition::model_set_for(state.model.model_mode, state.model.edition)?;
    let cat = state.catalog.as_ref()?;
    let models_dir = resolve_models_dir(&state.ctx.home);
    let loaded;
    let planned = match state.planned_for() {
        Some(p) => p,
        None => {
            loaded = br_fetch::Selection::load(&models_dir);
            &loaded
        }
    };
    Some(crate::install::remaining_model_bytes(&models_dir, cat, set, planned))
}

fn ready_summary(state: &WizardState) -> String {
    if let Some(remaining) = upgrade_remaining_bytes(state) {
        return strings::upgrade_download_summary(remaining);
    }
    let cat = state.catalog.as_ref();
    let planned = state.planned_for();
    match state.model.edition {
        Edition::Lite => strings::ready_lite_models_summary(state.model.model_mode, cat, planned),
        Edition::Full => strings::ready_models_summary(state.model.model_mode, cat, planned),
    }
}

fn item_top(hwnd: HWND, id: u16) -> Option<(HWND, i32, i32)> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    // SAFETY: hwnd is a live dialog page HWND on the UI thread.
    let ctrl = unsafe { GetDlgItem(Some(hwnd), i32::from(id)) }.ok()?;
    let mut r = RECT::default();
    // SAFETY: ctrl is a valid child control HWND returned by GetDlgItem and r is a valid stack out-pointer.
    unsafe { GetWindowRect(ctrl, &mut r) }.ok()?;
    let mut p = POINT {
        x: r.left,
        y: r.top,
    };
    // SAFETY: hwnd is a live dialog HWND and p is a valid stack in/out POINT.
    let _ = unsafe { ScreenToClient(hwnd, &mut p) };
    Some((ctrl, p.x, p.y))
}

fn restack_later_radio(hwnd: HWND, lite: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };
    let (Some((_, _, full_y)), Some((_, _, min_y)), Some((_, _, min_desc_y))) = (
        item_top(hwnd, IDC_MODELS_FULL),
        item_top(hwnd, IDC_MODELS_MINIMAL),
        item_top(hwnd, IDC_MODELS_MINIMAL_DESC),
    ) else {
        return;
    };
    let later_y = if lite {
        min_y
    } else {
        min_y + (min_y - full_y)
    };
    let desc_y = later_y + (min_desc_y - min_y);
    for (id, y) in [(IDC_MODELS_LATER, later_y), (IDC_MODELS_LATER_DESC, desc_y)] {
        if let Some((ctrl, x, _)) = item_top(hwnd, id) {
            // SAFETY: ctrl is a valid child control HWND returned by item_top on the UI thread.
            unsafe {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }
}

fn show_item(hwnd: HWND, id: u16, visible: bool) {
    // SAFETY: hwnd is a live dialog HWND on the UI thread.
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(hwnd), i32::from(id)) } {
        // SAFETY: ctrl is a valid child control HWND returned by GetDlgItem above.
        unsafe {
            let _ = ShowWindow(ctrl, if visible { SW_SHOW } else { SW_HIDE });
        }
    }
}

fn update_models_note(hwnd: HWND, state: &WizardState) {
    if state.model.action == Action::Modify
        && state.model.model_mode == ModelMode::Minimal
        && let Some(ref cat) = state.catalog
    {
        let models_dir = resolve_models_dir(&state.ctx.home);
        let prev = crate::registry::read_model_mode(&state.ctx);
        let to_remove = full_only_to_remove_on_modify(prev, &models_dir, cat);
        if !to_remove.is_empty() {
            let names: Vec<&str> = to_remove.iter().map(|c| c.id.as_str()).collect();
            let total_bytes: u64 = to_remove
                .iter()
                .fold(0u64, |acc, c| acc.saturating_add(c.bytes));
            let notice = strings::modify_removal_notice(&names, total_bytes);
            set_item_text(hwnd, IDC_MODELS_NOTE, &notice);
            return;
        }
    }
    set_item_text(hwnd, IDC_MODELS_NOTE, strings::MODELS_NOTE);
}

fn set_checked(hwnd: HWND, id: u16, checked: bool) {
    // SAFETY: hwnd is a live dialog HWND on the UI thread.
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(hwnd), i32::from(id)) } {
        let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
        // SAFETY: ctrl is a valid button control HWND returned by GetDlgItem above.
        unsafe {
            SendMessageW(ctrl, BM_SETCHECK, Some(WPARAM(state.0 as usize)), Some(LPARAM(0)));
        }
    }
}

fn is_checked(hwnd: HWND, id: u16) -> bool {
    // SAFETY: hwnd is a live dialog HWND on the UI thread.
    let Ok(ctrl) = (unsafe { GetDlgItem(Some(hwnd), i32::from(id)) }) else {
        return false;
    };
    // SAFETY: ctrl is a valid button control HWND returned by GetDlgItem above.
    let res = unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))) };
    res.0 as u32 == BST_CHECKED.0
}

fn enable_item(hwnd: HWND, id: u16, enabled: bool) {
    // SAFETY: hwnd is a live dialog HWND on the UI thread.
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(hwnd), i32::from(id)) } {
        // SAFETY: ctrl is a valid child control HWND returned by GetDlgItem above.
        unsafe {
            let _ = EnableWindow(ctrl, enabled);
        }
    }
}

fn make_int_resource(id: u16) -> PCWSTR {
    PCWSTR(usize::from(id) as *const u16)
}

fn loword(v: usize) -> u16 {
    (v & 0xFFFF) as u16
}

fn hiword(v: usize) -> u16 {
    ((v >> 16) & 0xFFFF) as u16
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    OsString::from(s).encode_wide().chain(Some(0)).collect()
}
