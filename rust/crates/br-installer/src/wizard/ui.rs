// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Owner-drawn Fluent Setup wizard window (plan 0.7.0 section 1).

mod access;

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use br_contracts::Edition;
use br_contracts::edition::{InstallChoice, install_choice};
use br_contracts::languages::LANGUAGES;
use br_fetch::Catalog;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    EndPaint, GetMonitorInfoW, HBRUSH, HMONITOR, InvalidateRect, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFO, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN,
    VK_END, VK_ESCAPE, VK_F4, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    HCURSOR, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IMAGE_ICON, KillTimer,
    LR_DEFAULTCOLOR, LR_SHARED, LoadCursorW, LoadImageW, MB_ICONERROR, MB_OK, MINMAXINFO, MSG, PostMessageW,
    PostQuitMessage, RegisterClassExW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetCursor, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WHEEL_DELTA, WINDOW_EX_STYLE,
    WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_EXITSIZEMOVE,
    WM_GETMINMAXINFO, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_PAINT, WM_SETCURSOR, WM_SETFOCUS, WM_SETICON, WM_SETTINGCHANGE, WM_SIZE, WM_SYSKEYDOWN, WM_THEMECHANGED,
    WM_TIMER, WNDCLASSEXW, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_OVERLAPPEDWINDOW,
};
use windows::core::{PCWSTR, w};

use crate::cli::{Action, CliArgs, load_dev_catalog};
use crate::ctx::{Ctx, to_wide_nul};
use crate::edition::{
    effective_build, installed_edition, resolve_edition, unsupported_windows_message,
};
use crate::error::{InstallError, exit_code};
use crate::extract::{available_disk_space, read_install_marker};
use crate::hwcheck;
use crate::hwcheck::HwIssue;
use crate::install::{
    InstallOpts, ModelMode, ModelsResult, ModifyOpts, Outcome, UninstallOpts,
    effective_model_mode, full_only_to_remove_on_modify, install_with_progress,
    modify_with_progress, preselected_model_mode, resolve_models_dir, uninstall_with_progress,
};
use crate::lang::{self, t};
use crate::log::log_line;
use crate::payload::read_license_text;
use crate::progress::{CancelGate, Press, Progress, Step};
use crate::strings;
use access::{Access, Item, Speech, TextKey};
use crate::wizard::fluent::{
    self, Canvas, Fonts, ImageOp, Palette, Painter, RectF, Rgb, TextOp, ThemeKind,
};
use crate::wizard::ids::{
    IDC_MODELS_FULL, IDC_MODELS_LATER, IDC_MODELS_MINIMAL, IDC_SYSCHECK_FULL, IDC_SYSCHECK_LITE,
    IDI_APP_ICON,
};
use crate::wizard::model::{
    FinishMessage, PageId, PlannedSelections, StartChoice, WizardButtons, WizardInit, WizardModel,
    format_finish_error, lite_model_mode_from_radio, model_mode_from_radio,
    models_radio_for, pages_for, scale_progress, show_system_check,
};
use crate::wizard::tour_player::TourPlayer;

const WM_APP_STEP: u32 = WM_APP + 1;
const WM_APP_BYTES: u32 = WM_APP + 2;
const WM_APP_DONE: u32 = WM_APP + 3;
const WM_APP_CHECKED: u32 = WM_APP + 4;
const CLASS_NAME: PCWSTR = w!("BetterRecallSetupFluent");
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

const TOUR_TIMER: usize = 0x7001;
const MARQUEE_TIMER: usize = 0x7002;
const MARQUEE_MS: u32 = 33;

const BASE_W_DIP: f32 = 680.0;
const BASE_H_DIP: f32 = 500.0;
const MIN_W_DIP: f32 = 580.0;
const MIN_H_DIP: f32 = 440.0;
const PAD_DIP: f32 = 24.0;
const HEADER_H_DIP: f32 = 72.0;
const FOOTER_H_DIP: f32 = 64.0;
const BTN_H_DIP: f32 = 34.0;
const BTN_MIN_W_DIP: f32 = 96.0;
const BTN_GAP_DIP: f32 = 8.0;
const CARD_RADIUS_DIP: f32 = 8.0;
const BTN_RADIUS_DIP: f32 = 4.0;
const SCROLL_W_DIP: f32 = 12.0;
const LANG_BOX_W_DIP: f32 = 320.0;
const LANG_BOX_H_DIP: f32 = 34.0;
const LANG_ITEM_H_DIP: f32 = 32.0;

fn wide(s: &str) -> Vec<u16> {
    fluent::wide(t(s))
}

fn measure_height(dc: windows::Win32::Graphics::Gdi::HDC, font: windows::Win32::Graphics::Gdi::HFONT, text: &str, width: i32) -> i32 {
    fluent::measure_height(dc, font, t(text), width)
}

fn measure_width(dc: windows::Win32::Graphics::Gdi::HDC, font: windows::Win32::Graphics::Gdi::HFONT, text: &str) -> i32 {
    fluent::measure_width(dc, font, t(text))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    Back,
    Next,
    Finish,
    Cancel,
    ThemeToggle,
    LangBox,
    LangItem(u8),
    StartUpgrade,
    StartFull,
    StartUninstall,
    LicenceScroll,
    LicenceAccept,
    EditionFull,
    EditionLite,
    SyscheckScroll,
    ModelsFull,
    ModelsMinimal,
    ModelsLater,
    ReadyStart,
    UninstallKeep,
    UninstallKeepModels,
    UninstallDelete,
    UninstallUnderstand,
    FinishScroll,
}

#[derive(Debug, Clone, Copy)]
struct ControlBox {
    id: ControlId,
    rect: RectF,
    enabled: bool,
}

#[derive(Debug, Clone, Copy)]
struct ScrollLayout {
    id: ControlId,
    viewport: RectF,
    track: RectF,
    thumb: RectF,
    max_scroll: i32,
}

#[derive(Default)]
struct Scene {
    controls: Vec<ControlBox>,
    scroll: Option<ScrollLayout>,
    tour_image: Option<RectF>,
    listening: bool,
    items: Vec<Item>,
}

impl Scene {
    fn say(&mut self, item: impl FnOnce() -> Item) {
        if self.listening {
            self.items.push(item());
        }
    }

    fn say_text(&mut self, key: TextKey, rect: RectF, text: &str, speech: Speech) {
        self.say(|| Item::Text { key, rect, text: t(text).to_string(), speech });
    }
}

struct WrappedCache {
    page: PageId,
    width: i32,
    dpi: u32,
    key: u64,
    lines: Vec<Vec<u16>>,
    line_h: i32,
}

struct WizardProgress {
    hwnd: isize,
    gate: Arc<CancelGate>,
    bytes_done: Arc<AtomicU64>,
    bytes_total: Arc<AtomicU64>,
    last_pos: AtomicU64,
}

impl Progress for WizardProgress {
    fn step(&self, step: Step) {
        self.gate.on_step(step);
        let hwnd = HWND(self.hwnd as *mut c_void);
        // SAFETY: PostMessageW is thread-safe and ignores an already-destroyed HWND; step is passed as an integer.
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
        // SAFETY: PostMessageW is thread-safe and ignores an already-destroyed HWND; pos is passed as an integer.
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

#[derive(Clone)]
struct RemainingCheck {
    edition: Edition,
    mode: ModelMode,
    models_dir: PathBuf,
    catalog: Catalog,
    set: br_fetch::ModelSet,
    planned: br_fetch::Selection,
    bytes: Arc<OnceLock<u64>>,
}

impl RemainingCheck {
    fn wait(&self) -> u64 {
        *self.bytes.get_or_init(|| {
            crate::install::remaining_model_bytes(&self.models_dir, &self.catalog, self.set, &self.planned)
        })
    }
}

struct FluentApp {
    hwnd: HWND,
    ctx: Ctx,
    models_outside: std::cell::OnceCell<Option<PathBuf>>,
    exe: PathBuf,
    allow_downgrade: bool,
    licence_text: String,
    catalog: Option<Catalog>,
    dev_catalog: Option<Catalog>,
    planned: PlannedSelections,
    remaining: Option<RemainingCheck>,
    model: WizardModel,
    page_ids: Vec<PageId>,
    page_index: usize,
    system_check: bool,
    first_language: usize,
    lang_open: bool,
    lang_hot: usize,
    picked_dark: Option<bool>,
    gate: Arc<CancelGate>,
    bytes_done: Arc<AtomicU64>,
    bytes_total: Arc<AtomicU64>,
    download_start: Option<Instant>,
    worker_started: bool,
    worker_handle: Option<JoinHandle<()>>,
    finish_message: Option<FinishMessage>,
    exit_code: i32,
    hw_issues: Vec<HwIssue>,
    windows_build: u32,
    installed_version: Option<String>,
    incoming_version: Option<String>,
    tour: Option<TourPlayer>,

    progress_status: String,
    progress_detail: String,
    progress_pos: u32,
    progress_marquee: bool,
    marquee_phase: f32,
    marquee_timer_on: bool,
    tour_timer_on: bool,
    cancel_pending: bool,

    dpi: u32,
    text_scale: f32,
    palette: Palette,
    reduced_motion: bool,
    fonts: Option<Fonts>,
    canvas: Option<Canvas>,
    scene: Scene,
    wrapped: Option<WrappedCache>,
    scroll_y: i32,
    wheel_rest: i32,
    drag_thumb: Option<(i32, i32)>,

    hover: Option<ControlId>,
    pressed: Option<ControlId>,
    focus: Option<ControlId>,
    show_focus: bool,
    tracking_mouse: bool,
    access: Access,
}

impl FluentApp {
    fn page(&self) -> PageId {
        self.page_ids[self.page_index]
    }

    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0 * self.text_scale
    }

    fn px(&self, dip: f32) -> f32 {
        dip * self.scale()
    }

    fn planned_for(&self) -> Option<&br_fetch::Selection> {
        self.planned.for_edition(self.model.edition)
    }

    fn refresh_theme(&mut self) {
        let (palette, reduced_motion) = fluent::current(&self.ctx.home, self.windows_build, self.picked_dark);
        self.palette = palette;
        self.reduced_motion = reduced_motion;
        if !self.hwnd.0.is_null() {
            fluent::apply_window(self.hwnd, &self.palette, self.windows_build);
        }
        if self.reduced_motion {
            self.stop_marquee_timer();
        } else if self.page() == PageId::Progress && self.progress_marquee {
            self.start_marquee_timer();
        }
        if let Some(tour) = self.tour.as_mut() {
            tour.state.still = self.reduced_motion;
        }
        self.wrapped = None;
    }

    fn refresh_text_scale(&mut self) {
        let before = self.text_scale;
        if self.hwnd.0.is_null() {
            return;
        }
        // SAFETY: self.hwnd is the live Setup window; the call only looks up its monitor.
        let room = work_area(unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTOPRIMARY) });
        let now = wanted_text_scale(self.dpi, room);
        if now == before {
            return;
        }
        self.text_scale = now;
        self.rebuild_fonts();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: self.px(BASE_W_DIP).round() as i32,
            bottom: self.px(BASE_H_DIP).round() as i32,
        };
        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
        // SAFETY: rc is a live stack RECT and self.hwnd is the live Setup window on its own thread.
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut rc, style, false, WINDOW_EX_STYLE(0), self.dpi);
            let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
            let (x, y) = centered_in(room, w, h);
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    fn buttons(&self) -> WizardButtons {
        let mut buttons = self.model.buttons_for(self.page());
        if !matches!(self.page(), PageId::Progress | PageId::Finish) {
            buttons.back = self.page_index > 0;
        }
        buttons
    }

    fn set_language(&mut self, index: usize) {
        lang::set_current(index);
        self.lang_hot = lang::current();
        self.rebuild_fonts();
        self.invalidate();
    }

    fn open_languages(&mut self) {
        self.lang_hot = lang::current();
        self.lang_open = true;
        self.hover = None;
        self.invalidate();
    }

    fn close_languages(&mut self) {
        if self.lang_open {
            self.lang_open = false;
            self.hover = None;
            self.invalidate();
        }
    }

    fn choose_start(&mut self, start: StartChoice) {
        self.model.choose_start(start);
        self.page_ids = self.model.pages_from_start(self.system_check);
        self.invalidate();
    }

    fn rebuild_fonts(&mut self) {
        self.fonts = Some(Fonts::new(self.scale(), self.windows_build));
        self.wrapped = None;
    }

    fn invalidate(&self) {
        self.access.changed();
        self.repaint();
    }

    fn repaint(&self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: self.hwnd is the live Setup window owned by this UI thread.
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn start_marquee_timer(&mut self) {
        if self.marquee_timer_on || self.reduced_motion || self.hwnd.0.is_null() {
            return;
        }
        // SAFETY: self.hwnd is the live Setup window on the UI thread and MARQUEE_TIMER is a unique timer ID.
        unsafe {
            if SetTimer(Some(self.hwnd), MARQUEE_TIMER, MARQUEE_MS, None) != 0 {
                self.marquee_timer_on = true;
            }
        }
    }

    fn stop_marquee_timer(&mut self) {
        if !self.marquee_timer_on || self.hwnd.0.is_null() {
            return;
        }
        // SAFETY: self.hwnd is the live Setup window and MARQUEE_TIMER was started on this window.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), MARQUEE_TIMER);
        }
        self.marquee_timer_on = false;
    }

    fn start_tour_timer(&mut self) {
        if self.tour_timer_on || self.hwnd.0.is_null() {
            return;
        }
        // SAFETY: self.hwnd is the live Setup window on the UI thread and TOUR_TIMER is a unique timer ID.
        unsafe {
            if SetTimer(
                Some(self.hwnd),
                TOUR_TIMER,
                crate::wizard::tour::FRAME_MS,
                None,
            ) != 0
            {
                self.tour_timer_on = true;
            }
        }
    }

    fn stop_tour_timer(&mut self) {
        if !self.tour_timer_on || self.hwnd.0.is_null() {
            return;
        }
        // SAFETY: self.hwnd is the live Setup window and TOUR_TIMER was started on this window.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TOUR_TIMER);
        }
        self.tour_timer_on = false;
    }

    fn go_to_page(&mut self, index: usize) {
        if index >= self.page_ids.len() {
            return;
        }
        self.page_index = index;
        self.lang_open = false;
        self.scroll_y = 0;
        self.wrapped = None;
        self.drag_thumb = None;
        self.hover = None;
        self.pressed = None;
        self.focus = self.default_focus();
        if self.page() == PageId::Ready {
            self.start_remaining_check();
        }
        if self.page() == PageId::Progress && !self.worker_started {
            self.worker_started = true;
            self.progress_marquee = true;
            self.progress_status = strings::step_label(Step::Verifying).to_string();
            self.progress_detail.clear();
            self.start_marquee_timer();
            self.spawn_worker();
        }
        self.invalidate();
    }

    fn default_focus(&self) -> Option<ControlId> {
        let buttons = self.buttons();
        match self.page() {
            PageId::Language => Some(ControlId::LangBox),
            PageId::Choose => Some(match self.model.start {
                StartChoice::Upgrade => ControlId::StartUpgrade,
                StartChoice::Full => ControlId::StartFull,
                StartChoice::Uninstall => ControlId::StartUninstall,
            }),
            PageId::Licence => {
                if self.model.licence_found {
                    Some(ControlId::LicenceAccept)
                } else {
                    Some(ControlId::Cancel)
                }
            }
            PageId::SystemCheck => {
                if self.model.full_edition_enabled() && self.model.edition == Edition::Full {
                    Some(ControlId::EditionFull)
                } else if self.model.lite_edition_enabled() {
                    Some(ControlId::EditionLite)
                } else {
                    Some(ControlId::Cancel)
                }
            }
            PageId::Models => Some(match (self.model.edition, self.model.model_mode) {
                (Edition::Lite, ModelMode::Later) => ControlId::ModelsLater,
                (Edition::Lite, _) => ControlId::ModelsFull,
                (Edition::Full, ModelMode::Full) => ControlId::ModelsFull,
                (Edition::Full, ModelMode::Minimal) => ControlId::ModelsMinimal,
                (Edition::Full, ModelMode::Later) => ControlId::ModelsLater,
            }),
            PageId::Ready => Some(ControlId::Next),
            PageId::UninstallConfirm => Some(if !self.model.delete_data {
                ControlId::UninstallKeep
            } else if self.model.keep_models {
                ControlId::UninstallKeepModels
            } else {
                ControlId::UninstallDelete
            }),
            PageId::Progress => buttons.cancel.then_some(ControlId::Cancel),
            PageId::Finish => Some(ControlId::Finish),
        }
    }

    fn spawn_worker(&mut self) {
        let mut ctx = self.ctx.clone();
        ctx.start_after = self.ctx.start_after && self.model.start_after;
        let exe = self.exe.clone();
        let action = self.model.action;
        let allow_downgrade = self.allow_downgrade;
        let model_mode = self.model.model_mode;
        let edition = self.model.edition_for_install();
        let remaining = self.current_remaining_check().cloned();
        let delete_data = self.model.delete_data;
        let keep_models = delete_data && self.model.keep_models;
        let hwnd_raw = self.hwnd.0 as isize;
        let gate = Arc::clone(&self.gate);
        let bytes_done = Arc::clone(&self.bytes_done);
        let bytes_total = Arc::clone(&self.bytes_total);
        let dev_catalog = self.dev_catalog.clone();
        let language = lang::current();
        let new_language = (language != self.first_language).then_some(LANGUAGES[language].0);
        let picked_dark = self.picked_dark;

        let handle = thread::spawn(move || {
            let progress = WizardProgress {
                hwnd: hwnd_raw,
                gate,
                bytes_done,
                bytes_total,
                last_pos: AtomicU64::new(u64::MAX),
            };
            if action == Action::Install {
                match new_language {
                    Some(code) => {
                        if let Err(e) = crate::registry::write_setup_language(&ctx, code) {
                            log_line(&ctx.home, &format!("setup language not saved: {e}"));
                        }
                    }
                    None => crate::registry::clear_setup_language(&ctx),
                }
                if let Err(e) = crate::registry::hand_over_setup_theme(&ctx, picked_dark) {
                    log_line(&ctx.home, &format!("setup theme not saved: {e}"));
                }
            }
            let result = match action {
                Action::Install => install_with_progress(
                    &ctx,
                    &exe,
                    &InstallOpts {
                        allow_downgrade,
                        model_mode,
                        skip_model_download: remaining.is_some_and(|r| r.wait() == 0),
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
            if action == Action::Install && result.is_err() {
                crate::registry::clear_setup_language(&ctx);
                if picked_dark.is_some() {
                    crate::registry::clear_setup_theme(&ctx);
                }
            }
            let ptr = Box::into_raw(Box::new(result));
            let target = HWND(hwnd_raw as *mut c_void);
            // SAFETY: PostMessageW is thread-safe and transfers ownership of the boxed Result to WM_APP_DONE on the UI thread.
            unsafe {
                let _ = PostMessageW(Some(target), WM_APP_DONE, WPARAM(0), LPARAM(ptr as isize));
            }
        });
        self.worker_handle = Some(handle);
    }

    fn current_remaining_check(&self) -> Option<&RemainingCheck> {
        self.remaining
            .as_ref()
            .filter(|r| r.edition == self.model.edition && r.mode == self.model.model_mode)
    }

    fn start_remaining_check(&mut self) {
        if self.current_remaining_check().is_some() {
            return;
        }
        self.remaining = None;
        let models_dir = resolve_models_dir(&self.ctx.home);
        if !self.model.upgrade && !self.model.installed && !models_dir.is_dir() {
            return;
        }
        let (Some(set), Some(catalog)) = (
            crate::edition::model_set_for(self.model.model_mode, self.model.edition),
            self.catalog.clone(),
        ) else {
            return;
        };
        let planned = match self.planned_for() {
            Some(p) => p.clone(),
            None => br_fetch::Selection::load(&models_dir),
        };
        let check = RemainingCheck {
            edition: self.model.edition,
            mode: self.model.model_mode,
            models_dir,
            catalog,
            set,
            planned,
            bytes: Arc::default(),
        };
        self.remaining = Some(check.clone());
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            check.wait();
            // SAFETY: PostMessageW is thread-safe and carries no pointers; a closed window only makes it fail.
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut c_void)), WM_APP_CHECKED, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn ready_summary(&self) -> String {
        if let Some(check) = self.current_remaining_check() {
            return match check.bytes.get() {
                Some(&remaining) if remaining > 0 && self.installed_version.is_some() => {
                    format!("{}\r\n{}", strings::upgrade_download_summary(remaining), t(strings::UPGRADE_MODELS_NOTE))
                }
                Some(&remaining) => strings::upgrade_download_summary(remaining),
                None => t(strings::READY_CHECKING_MODELS).to_string(),
            };
        }
        let cat = self.catalog.as_ref();
        let planned = self.planned_for();
        match self.model.edition {
            Edition::Lite => {
                strings::ready_lite_models_summary(self.model.model_mode, cat, planned)
            }
            Edition::Full => strings::ready_models_summary(self.model.model_mode, cat, planned),
        }
    }

    fn models_note(&self) -> String {
        if self.model.action == Action::Modify
            && self.model.model_mode == ModelMode::Minimal
            && let Some(ref cat) = self.catalog
        {
            let models_dir = resolve_models_dir(&self.ctx.home);
            let prev = crate::registry::read_model_mode(&self.ctx);
            let to_remove = full_only_to_remove_on_modify(prev, &models_dir, cat);
            if !to_remove.is_empty() {
                let names: Vec<&str> = to_remove.iter().map(|c| c.id.as_str()).collect();
                let total_bytes: u64 = to_remove
                    .iter()
                    .fold(0u64, |acc, c| acc.saturating_add(c.bytes));
                return strings::modify_removal_notice(&names, total_bytes);
            }
        }
        strings::MODELS_NOTE.to_string()
    }

    fn press_cancel(&mut self) {
        if self.page() == PageId::Progress {
            if self.model.can_cancel() && !self.cancel_pending {
                // LOCK: CancelGate atomically coordinates UI cancel clicks against the worker's point-of-no-return commit.
                let label = match self.gate.press() {
                    Press::StopDownload => Some(strings::PROGRESS_STOPPING_DOWNLOAD),
                    Press::Cancel => Some(strings::PROGRESS_CANCELLING),
                    Press::Ignored => None,
                };
                if let Some(label) = label {
                    self.progress_status = label.to_string();
                    self.cancel_pending = true;
                    self.invalidate();
                }
            }
            return;
        }
        // SAFETY: self.hwnd is the live Setup window owned by this UI thread.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn activate(&mut self, id: ControlId) {
        match id {
            ControlId::Back => {
                if self.page_index > 0 {
                    self.go_to_page(self.page_index - 1);
                }
            }
            ControlId::Next => {
                let buttons = self.buttons();
                if buttons.next && self.page_index + 1 < self.page_ids.len() {
                    self.go_to_page(self.page_index + 1);
                }
            }
            ControlId::Finish => {
                // SAFETY: self.hwnd is the live Setup window owned by this UI thread.
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            ControlId::Cancel => self.press_cancel(),
            ControlId::ThemeToggle => {
                self.picked_dark = Some(self.palette.kind != ThemeKind::Dark);
                self.refresh_theme();
                self.invalidate();
            }
            ControlId::LangBox => self.open_languages(),
            ControlId::LangItem(i) => {
                self.close_languages();
                self.focus = Some(ControlId::LangBox);
                self.set_language(usize::from(i));
            }
            ControlId::StartUpgrade => self.choose_start(StartChoice::Upgrade),
            ControlId::StartFull => self.choose_start(StartChoice::Full),
            ControlId::StartUninstall => self.choose_start(StartChoice::Uninstall),
            ControlId::LicenceAccept => {
                if self.model.licence_found {
                    self.model.licence_accepted = !self.model.licence_accepted;
                    self.invalidate();
                }
            }
            ControlId::EditionFull => {
                self.model.pick_edition(IDC_SYSCHECK_FULL);
                self.invalidate();
            }
            ControlId::EditionLite => {
                self.model.pick_edition(IDC_SYSCHECK_LITE);
                self.invalidate();
            }
            ControlId::ModelsFull | ControlId::ModelsMinimal | ControlId::ModelsLater => {
                let raw = match id {
                    ControlId::ModelsFull => IDC_MODELS_FULL,
                    ControlId::ModelsMinimal => IDC_MODELS_MINIMAL,
                    ControlId::ModelsLater => IDC_MODELS_LATER,
                    _ => unreachable!(),
                };
                let mode = match self.model.edition {
                    Edition::Lite => lite_model_mode_from_radio(raw, self.model.model_mode),
                    Edition::Full => model_mode_from_radio(raw),
                };
                if let Some(m) = mode {
                    self.model.model_mode = m;
                    self.invalidate();
                }
            }
            ControlId::ReadyStart => {
                self.model.start_after = !self.model.start_after;
                self.invalidate();
            }
            ControlId::UninstallKeep => {
                self.model.choose_uninstall(false, false);
                self.invalidate();
            }
            ControlId::UninstallKeepModels => {
                self.model.choose_uninstall(true, true);
                self.invalidate();
            }
            ControlId::UninstallDelete => {
                self.model.choose_uninstall(true, false);
                self.invalidate();
            }
            ControlId::UninstallUnderstand => {
                self.model.delete_understood = !self.model.delete_understood;
                self.invalidate();
            }
            ControlId::LicenceScroll | ControlId::SyscheckScroll | ControlId::FinishScroll => {}
        }
    }

    fn on_step(&mut self, step: Step) {
        self.model.on_step(step);
        if matches!(step, Step::DownloadingModels | Step::StagingModels) {
            if self.tour.is_none() {
                self.tour = TourPlayer::load(&self.exe, self.model.edition, self.reduced_motion);
            }
            let box_size = self.estimate_tour_box();
            if let Some(tour) = self.tour.as_mut() {
                tour.state.still = self.reduced_motion;
                tour.start(box_size);
                self.start_tour_timer();
            }
            self.download_start = Some(Instant::now());
            self.progress_marquee = false;
            self.stop_marquee_timer();
        } else {
            self.stop_tour_timer();
            if let Some(tour) = self.tour.as_mut() {
                tour.stop();
            }
            if step == Step::Extracting {
                self.download_start = None;
                self.progress_detail.clear();
                self.progress_marquee = false;
                self.stop_marquee_timer();
            } else if step != Step::Done {
                self.download_start = None;
                self.progress_detail.clear();
                self.progress_marquee = true;
                self.start_marquee_timer();
            } else {
                self.progress_detail.clear();
                self.progress_marquee = false;
                self.stop_marquee_timer();
            }
        }
        self.progress_status = if self.gate.cancelled() && step != Step::Done {
            self.cancel_pending = true;
            strings::PROGRESS_CANCELLING.to_string()
        } else {
            strings::step_label(step).to_string()
        };
        self.invalidate();
    }

    fn on_bytes(&mut self, pos: u32) {
        self.progress_marquee = false;
        self.stop_marquee_timer();
        self.progress_pos = pos.min(1000);
        if matches!(self.model.current_step, Some(Step::DownloadingModels | Step::StagingModels)) {
            let done = self.bytes_done.load(Ordering::Relaxed);
            let total = self.bytes_total.load(Ordering::Relaxed);
            let elapsed = self
                .download_start
                .map_or_else(std::time::Duration::default, |t| t.elapsed());
            self.progress_detail = strings::format_download_progress(done, total, elapsed);
        }
        self.invalidate();
    }

    fn on_done(&mut self, result: Result<Outcome, InstallError>) {
        self.model.work_done = true;
        self.stop_marquee_timer();
        self.stop_tour_timer();
        if let Some(tour) = self.tour.as_mut() {
            tour.stop();
        }
        match result {
            Ok(ref outcome) => {
                self.exit_code = match outcome {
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
                let mut msg = self.model.finish_message(outcome);
                if let Outcome::Installed { version, .. } = outcome
                    && self.model.edition == Edition::Lite
                {
                    msg.summary =
                        strings::finish_installed_as(Edition::Lite.product_name(), version);
                }
                self.finish_message = Some(msg);
            }
            Err(ref err) => {
                self.exit_code = err.exit_code();
                self.finish_message = Some(format_finish_error(err));
            }
        }
        if let Some(finish_idx) = self.page_ids.iter().position(|&p| p == PageId::Finish) {
            self.go_to_page(finish_idx);
        } else {
            self.invalidate();
        }
    }

    fn estimate_tour_box(&self) -> (u32, u32) {
        if let Some(r) = self.scene.tour_image {
            return (r.w.round().max(1.0) as u32, r.h.round().max(1.0) as u32);
        }
        let w = (self.px(380.0)).round().max(1.0) as u32;
        let h = ((w as u64 * 9) / 16).max(1) as u32;
        (w, h)
    }

    fn scroll_by_wheel(&mut self, delta: i32) {
        let step = (self.px(20.0)).round().max(12.0) as i32;
        let moved = self.wheel_rest - delta * 3 * step;
        self.wheel_rest = moved % WHEEL_DELTA as i32;
        self.scroll_by(moved / WHEEL_DELTA as i32);
    }

    fn scroll_by(&mut self, delta_px: i32) {
        let Some(scroll) = self.scene.scroll else {
            return;
        };
        if scroll.max_scroll <= 0 {
            return;
        }
        let next = (self.scroll_y + delta_px).clamp(0, scroll.max_scroll);
        if next != self.scroll_y {
            self.scroll_y = next;
            self.invalidate();
        }
    }

    fn cycle_focus(&mut self, back: bool) {
        let list: Vec<ControlId> = self
            .scene
            .controls
            .iter()
            .filter(|c| c.enabled)
            .map(|c| c.id)
            .collect();
        if list.is_empty() {
            self.focus = None;
            return;
        }
        let next = match self.focus.and_then(|f| list.iter().position(|&x| x == f)) {
            Some(i) if back => list[(i + list.len() - 1) % list.len()],
            Some(i) => list[(i + 1) % list.len()],
            None if back => *list.last().unwrap(),
            None => list[0],
        };
        self.focus = Some(next);
        self.show_focus = true;
        self.invalidate();
    }

    fn handle_arrow(&mut self, dir: i32, horizontal: bool) {
        self.show_focus = true;
        if self.focus == Some(ControlId::LangBox) && !horizontal {
            let last = LANGUAGES.len() as i32 - 1;
            self.set_language((lang::current() as i32 + dir).clamp(0, last) as usize);
            return;
        }
        if let Some(focused) = self.focus {
            if let Some(group) = self.radio_group_for(focused) {
                let enabled: Vec<ControlId> = group
                    .into_iter()
                    .filter(|id| {
                        self.scene
                            .controls
                            .iter()
                            .any(|c| c.id == *id && c.enabled)
                    })
                    .collect();
                if let Some(pos) = enabled.iter().position(|&id| id == focused) {
                    let next_pos =
                        (pos as i32 + dir).rem_euclid(enabled.len() as i32) as usize;
                    let target = enabled[next_pos];
                    self.focus = Some(target);
                    self.activate(target);
                    return;
                }
            }
            if matches!(
                focused,
                ControlId::LicenceScroll | ControlId::SyscheckScroll | ControlId::FinishScroll
            ) && !horizontal
            {
                let step = (self.px(28.0)).round() as i32;
                self.scroll_by(dir * step);
                return;
            }
            if horizontal
                && matches!(
                    focused,
                    ControlId::Back
                        | ControlId::Next
                        | ControlId::Finish
                        | ControlId::Cancel
                        | ControlId::ThemeToggle
                )
            {
                self.cycle_focus(dir < 0);
                return;
            }
        }
        if !horizontal && self.scene.scroll.is_some() {
            let step = (self.px(28.0)).round() as i32;
            self.scroll_by(dir * step);
        } else {
            self.cycle_focus(dir < 0);
        }
    }

    fn radio_group_for(&self, id: ControlId) -> Option<Vec<ControlId>> {
        match id {
            ControlId::StartUpgrade | ControlId::StartFull | ControlId::StartUninstall => {
                Some(vec![
                    ControlId::StartUpgrade,
                    ControlId::StartFull,
                    ControlId::StartUninstall,
                ])
            }
            ControlId::EditionFull | ControlId::EditionLite => {
                Some(vec![ControlId::EditionFull, ControlId::EditionLite])
            }
            ControlId::ModelsFull | ControlId::ModelsMinimal | ControlId::ModelsLater => {
                if self.model.edition == Edition::Lite {
                    Some(vec![ControlId::ModelsFull, ControlId::ModelsLater])
                } else {
                    Some(vec![
                        ControlId::ModelsFull,
                        ControlId::ModelsMinimal,
                        ControlId::ModelsLater,
                    ])
                }
            }
            ControlId::UninstallKeep
            | ControlId::UninstallKeepModels
            | ControlId::UninstallDelete => Some(vec![
                ControlId::UninstallKeep,
                ControlId::UninstallKeepModels,
                ControlId::UninstallDelete,
            ]),
            _ => None,
        }
    }

    fn on_language_key(&mut self, vk: u16) {
        let last = LANGUAGES.len() - 1;
        let hot = match vk {
            v if v == VK_UP.0 => self.lang_hot.saturating_sub(1),
            v if v == VK_DOWN.0 => (self.lang_hot + 1).min(last),
            v if v == VK_HOME.0 || v == VK_PRIOR.0 => 0,
            v if v == VK_END.0 || v == VK_NEXT.0 => last,
            v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
                self.activate(ControlId::LangItem(self.lang_hot as u8));
                return;
            }
            v if v == VK_ESCAPE.0 || v == VK_TAB.0 || v == VK_F4.0 => {
                self.close_languages();
                return;
            }
            _ => return,
        };
        self.lang_hot = hot;
        self.invalidate();
    }

    fn on_key(&mut self, vk: u16) {
        if self.lang_open {
            self.on_language_key(vk);
            return;
        }
        if vk == VK_F4.0 && self.focus == Some(ControlId::LangBox) {
            self.open_languages();
            return;
        }
        if vk == VK_TAB.0 {
            // SAFETY: GetKeyState reads the calling thread's keyboard state for Shift.
            let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
            self.cycle_focus(shift);
            return;
        }
        if vk == VK_ESCAPE.0 {
            self.press_cancel();
            return;
        }
        if vk == VK_UP.0 {
            self.handle_arrow(-1, false);
            return;
        }
        if vk == VK_DOWN.0 {
            self.handle_arrow(1, false);
            return;
        }
        if vk == VK_LEFT.0 {
            self.handle_arrow(-1, true);
            return;
        }
        if vk == VK_RIGHT.0 {
            self.handle_arrow(1, true);
            return;
        }
        if vk == VK_PRIOR.0 || vk == VK_NEXT.0 || vk == VK_HOME.0 || vk == VK_END.0 {
            if let Some(scroll) = self.scene.scroll {
                let page = (scroll.viewport.h * 0.85).round().max(40.0) as i32;
                if vk == VK_PRIOR.0 {
                    self.scroll_by(-page);
                } else if vk == VK_NEXT.0 {
                    self.scroll_by(page);
                } else if vk == VK_HOME.0 {
                    self.scroll_by(-scroll.max_scroll);
                } else {
                    self.scroll_by(scroll.max_scroll);
                }
            }
            return;
        }
        if vk == VK_SPACE.0 {
            if let Some(id) = self.focus
                && self.is_enabled(id)
            {
                self.show_focus = true;
                self.activate(id);
            }
            return;
        }
        if vk == VK_RETURN.0 {
            if let Some(id) = self.focus
                && matches!(
                    id,
                    ControlId::Back
                        | ControlId::Next
                        | ControlId::Finish
                        | ControlId::Cancel
                        | ControlId::ThemeToggle
                )
                && self.is_enabled(id)
            {
                self.activate(id);
                return;
            }
            let buttons = self.buttons();
            if buttons.finish {
                self.activate(ControlId::Finish);
            } else if buttons.next {
                self.activate(ControlId::Next);
            }
        }
    }

    fn is_enabled(&self, id: ControlId) -> bool {
        self.scene
            .controls
            .iter()
            .any(|c| c.id == id && c.enabled)
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<ControlId> {
        self.scene
            .controls
            .iter()
            .rev()
            .find(|c| c.enabled && c.rect.contains(x, y))
            .map(|c| c.id)
    }

    fn on_mouse_move(&mut self, x: i32, y: i32) {
        if !self.tracking_mouse && !self.hwnd.0.is_null() {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: tme.cbSize matches sizeof(TRACKMOUSEEVENT) and self.hwnd is live on the UI thread.
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            self.tracking_mouse = true;
        }
        if let Some((start_y, start_scroll)) = self.drag_thumb
            && let Some(scroll) = self.scene.scroll
        {
            let usable = (scroll.track.h - scroll.thumb.h).max(1.0);
            let delta_px = (y - start_y) as f32;
            let next = (start_scroll as f32 + delta_px * (scroll.max_scroll as f32 / usable))
                .round() as i32;
            let clamped = next.clamp(0, scroll.max_scroll);
            if clamped != self.scroll_y {
                self.scroll_y = clamped;
                self.invalidate();
            }
            return;
        }
        let next_hover = self.hit_test(x as f32, y as f32);
        if next_hover != self.hover {
            self.hover = next_hover;
            if let Some(ControlId::LangItem(i)) = next_hover {
                self.lang_hot = usize::from(i);
            }
            self.invalidate();
        }
    }

    fn on_mouse_down(&mut self, x: i32, y: i32) {
        self.show_focus = false;
        let (fx, fy) = (x as f32, y as f32);
        if let Some(scroll) = self.scene.scroll
            && scroll.max_scroll > 0
            && scroll.track.contains(fx, fy)
        {
            if scroll.thumb.contains(fx, fy) {
                self.drag_thumb = Some((y, self.scroll_y));
                // SAFETY: self.hwnd is live on the UI thread during thumb dragging.
                unsafe {
                    let _ = SetCapture(self.hwnd);
                }
            } else {
                let page = (scroll.viewport.h * 0.85).round().max(40.0) as i32;
                let dir = if fy < scroll.thumb.y { -1 } else { 1 };
                self.scroll_by(dir * page);
            }
            self.focus = Some(scroll.id);
            return;
        }
        let hit = self.hit_test(fx, fy);
        if hit.is_none() {
            self.close_languages();
        }
        self.pressed = hit;
        if let Some(id) = hit {
            if !matches!(id, ControlId::LangItem(_)) {
                self.focus = Some(id);
            }
            // SAFETY: self.hwnd is live on the UI thread during button press capture.
            unsafe {
                let _ = SetCapture(self.hwnd);
            }
        }
        self.invalidate();
    }

    fn on_mouse_up(&mut self, x: i32, y: i32) {
        if self.drag_thumb.take().is_some() {
            // SAFETY: ReleaseCapture balances SetCapture called when thumb dragging began.
            unsafe {
                let _ = ReleaseCapture();
            }
            return;
        }
        let was_pressed = self.pressed.take();
        if was_pressed.is_some() {
            // SAFETY: ReleaseCapture balances SetCapture called on mouse down.
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        let hit = self.hit_test(x as f32, y as f32);
        self.hover = hit;
        if let Some(id) = was_pressed
            && hit == Some(id)
        {
            self.activate(id);
        }
        self.invalidate();
    }

    fn header_text(&self) -> &'static str {
        if self.page() == PageId::Finish
            && let Some(ref msg) = self.finish_message
        {
            if self.model.upgrade && msg.header == strings::FINISH_HEADER_INSTALL {
                return strings::FINISH_HEADER_UPGRADE;
            }
            return msg.header;
        }
        self.model.header(self.page())
    }

    fn paint(&mut self, hdc: windows::Win32::Graphics::Gdi::HDC) {
        let mut rc = RECT::default();
        // SAFETY: self.hwnd is the live Setup window and &mut rc is a valid stack out-pointer.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);
        let need_new = self
            .canvas
            .as_ref()
            .is_none_or(|c| c.w != w || c.h != h);
        if need_new {
            self.canvas = Canvas::new(w, h);
        }
        if self.fonts.is_none() {
            self.fonts = Some(Fonts::new(self.scale(), self.windows_build));
        }

        let mut painter = Painter::default();
        let scene = self.build_scene(w, h, &mut painter);
        if let Some(tour_rect) = scene.tour_image {
            let want = (
                tour_rect.w.round().max(1.0) as u32,
                tour_rect.h.round().max(1.0) as u32,
            );
            if let Some(tour) = self.tour.as_mut()
                && tour.visible
            {
                tour.resize(want);
                if let Some((bmp, fw, fh)) = tour.frame() {
                    let ix = tour_rect.x.round() as i32 + ((tour_rect.w.round() as i32 - fw) / 2);
                    let iy = tour_rect.y.round() as i32 + ((tour_rect.h.round() as i32 - fh) / 2);
                    painter.image(ImageOp {
                        bmp,
                        x: ix,
                        y: iy,
                        w: fw,
                        h: fh,
                    });
                }
            }
        }
        self.scene = scene;
        let bg = self.palette.bg;
        let key_out = self.palette.mica;
        if let Some(canvas) = self.canvas.as_mut() {
            canvas.render(bg, &painter, key_out);
            canvas.present(hdc);
        }
    }

    fn ensure_wrapped(&mut self, page: PageId, text: &str, width: i32, font: windows::Win32::Graphics::Gdi::HFONT) {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for b in text.bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let valid = self.wrapped.as_ref().is_some_and(|c| {
            c.page == page && c.width == width && c.dpi == self.dpi && c.key == hash
        });
        if valid {
            return;
        }
        let dc = fluent::measure_dc();
        let line_h = fluent::line_height(dc, font);
        let lines = fluent::wrap_lines(dc, font, text, width);
        fluent::free_dc(dc);
        self.wrapped = Some(WrappedCache {
            page,
            width,
            dpi: self.dpi,
            key: hash,
            lines,
            line_h,
        });
    }

    fn build_scene(&mut self, w: i32, h: i32, painter: &mut Painter) -> Scene {
        let mut scene = Scene {
            listening: self.access.active(),
            ..Scene::default()
        };
        let s = self.scale();
        let p = self.palette.clone();
        let fonts = self.fonts.as_ref().expect("fonts initialized");
        let (f_body, f_strong, f_caption, f_subtitle, f_icons) = (
            fonts.body,
            fonts.body_strong,
            fonts.caption,
            fonts.subtitle,
            fonts.icons,
        );
        let pad = PAD_DIP * s;
        let header_h = HEADER_H_DIP * s;
        let footer_h = FOOTER_H_DIP * s;
        let fw = w as f32;
        let fh = h as f32;

        let step_label = strings::step_of(self.page_index + 1, self.page_ids.len());
        let dc = fluent::measure_dc();
        let step_w = (measure_width(dc, f_caption, &step_label) as f32 + 4.0).min(fw * 0.35);
        let title_w = (fw - pad * 2.0 - step_w - self.px(12.0)).max(1.0);
        let title_box = RectF::new(pad, self.px(18.0), title_w, self.px(34.0));
        let title_rc = title_box.to_rect();
        scene.say_text(TextKey::Title, title_box, self.header_text(), Speech::Quiet);
        painter.text(TextOp {
            font: f_subtitle,
            text: wide(self.header_text()),
            rect: title_rc,
            color: p.text,
            flags: DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            clip: None,
            single: false,
        });
        let step_box = RectF::new(fw - pad - step_w, self.px(24.0), step_w, self.px(22.0));
        let step_rc = step_box.to_rect();
        scene.say_text(TextKey::Step, step_box, &step_label, Speech::Quiet);
        painter.text(TextOp {
            font: f_caption,
            text: wide(&step_label),
            rect: step_rc,
            color: p.text2,
            flags: DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            clip: None,
            single: false,
        });

        let content_top = header_h;
        let content_bottom = (fh - footer_h).max(content_top + 1.0);
        let content_w = (fw - pad * 2.0).max(1.0);

        match self.page() {
            PageId::Language => self.build_language(
                dc, pad, content_top, content_w, &mut scene, painter, &p, f_body, f_strong,
                f_caption, f_icons,
            ),
            PageId::Choose => self.build_choose(
                dc, pad, content_top, content_w, &mut scene, painter, &p, f_body, f_strong,
                f_caption,
            ),
            PageId::Licence => self.build_licence(
                dc,
                pad,
                content_top,
                content_bottom,
                content_w,
                &mut scene,
                painter,
                &p,
                f_body,
                f_caption,
                f_icons,
            ),
            PageId::SystemCheck => self.build_syscheck(
                dc,
                pad,
                content_top,
                content_bottom,
                content_w,
                &mut scene,
                painter,
                &p,
                f_strong,
                f_caption,
            ),
            PageId::Models => self.build_models(
                dc,
                pad,
                content_top,
                content_bottom,
                content_w,
                &mut scene,
                painter,
                &p,
                f_body,
                f_strong,
                f_caption,
            ),
            PageId::Ready => self.build_ready(
                dc,
                pad,
                content_top,
                content_bottom,
                content_w,
                &mut scene,
                painter,
                &p,
                f_body,
                f_strong,
                f_caption,
                f_icons,
            ),
            PageId::UninstallConfirm => self.build_uninstall(
                dc,
                pad,
                content_top,
                content_bottom,
                content_w,
                &mut scene,
                painter,
                &p,
                f_body,
                f_strong,
                f_caption,
                f_icons,
            ),
            PageId::Progress => self.build_progress(
                dc,
                pad,
                content_top,
                content_bottom,
                content_w,
                &mut scene,
                painter,
                &p,
                f_body,
                f_strong,
                f_caption,
            ),
            PageId::Finish => self.build_finish(
                dc,
                pad,
                content_top,
                content_bottom,
                content_w,
                &mut scene,
                painter,
                &p,
                f_body,
                f_strong,
                f_caption,
                f_icons,
            ),
        }

        let footer_y = fh - footer_h;
        painter.fill(RectF::new(0.0, footer_y, fw, footer_h), 0.0, p.footer);
        painter.fill(RectF::new(0.0, footer_y, fw, self.px(1.0).max(1.0)), 0.0, p.divider);
        self.build_footer(dc, fw, footer_y, footer_h, pad, &mut scene, painter, &p, f_body);
        if self.lang_open {
            self.build_language_list(content_bottom, &mut scene, painter, &p);
        }

        fluent::free_dc(dc);
        scene
    }

    #[allow(clippy::too_many_arguments)]
    fn build_language(
        &self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        top: f32,
        w: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
        f_strong: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
        f_icons: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let mut y = top;
        let width = w.round() as i32;
        let lh = measure_height(dc, f_strong, strings::LANGUAGE_LABEL, width) as f32;
        painter.text(TextOp {
            font: f_strong,
            text: wide(strings::LANGUAGE_LABEL),
            rect: RectF::new(x, y, w, lh).to_rect(),
            color: p.text,
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });
        scene.say_text(TextKey::Intro, RectF::new(x, y, w, lh), strings::LANGUAGE_LABEL, Speech::Quiet);
        y += lh + self.px(8.0);

        let id = ControlId::LangBox;
        let rect = RectF::new(x, y, w.min(self.px(LANG_BOX_W_DIP)), self.px(LANG_BOX_H_DIP));
        let r = self.px(BTN_RADIUS_DIP);
        let bg = if self.pressed == Some(id) {
            p.control_pressed
        } else if self.hover == Some(id) {
            p.control_hover
        } else {
            p.control
        };
        painter.fill(rect, r, bg);
        painter.stroke(rect, r, 1.0, p.control_stroke_bottom);
        if self.show_focus && self.focus == Some(id) && !self.lang_open {
            self.draw_focus_ring(rect, r, painter, p);
        }
        let arrow_w = self.px(36.0);
        painter.text(TextOp {
            font: f_body,
            text: fluent::wide(LANGUAGES[lang::current()].1),
            rect: RectF::new(x + self.px(12.0), y, rect.w - self.px(12.0) - arrow_w, rect.h).to_rect(),
            color: p.control_text,
            flags: DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            clip: None,
            single: false,
        });
        painter.text(TextOp {
            font: f_icons,
            text: fluent::wide("\u{E70D}"),
            rect: RectF::new(rect.x + rect.w - arrow_w, y, arrow_w, rect.h).to_rect(),
            color: if p.kind == ThemeKind::HighContrast { p.control_text } else { p.text2 },
            flags: DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            clip: None,
            single: false,
        });
        scene.controls.push(ControlBox {
            id,
            rect,
            enabled: true,
        });
        scene.say(|| Item::Languages { rect, name: t(strings::LANGUAGE_LABEL).to_string() });
        y += rect.h + self.px(12.0);

        let nh = measure_height(dc, f_caption, strings::LANGUAGE_NOTE, width) as f32;
        scene.say_text(TextKey::Note, RectF::new(x, y, w, nh), strings::LANGUAGE_NOTE, Speech::WithPage);
        painter.text(TextOp {
            font: f_caption,
            text: wide(strings::LANGUAGE_NOTE),
            rect: RectF::new(x, y, w, nh).to_rect(),
            color: p.text2,
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });
    }

    fn build_language_list(
        &self,
        bottom: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
    ) {
        let Some(fonts) = self.fonts.as_ref() else {
            return;
        };
        let Some(anchor) = scene
            .controls
            .iter()
            .find(|c| c.id == ControlId::LangBox)
            .map(|c| c.rect)
        else {
            return;
        };
        scene.controls.clear();
        let inset = self.px(4.0);
        let top = anchor.y + anchor.h + self.px(4.0);
        let room = (bottom - self.px(8.0) - top - inset * 2.0) / LANGUAGES.len() as f32;
        let item_h = self.px(LANG_ITEM_H_DIP).min(room).max(self.px(18.0));
        let list = RectF::new(anchor.x, top, anchor.w, item_h * LANGUAGES.len() as f32 + inset * 2.0);
        painter.drop_texts_under(list);
        painter.fill(list, self.px(CARD_RADIUS_DIP), p.card);
        painter.stroke(list, self.px(CARD_RADIUS_DIP), 1.0, p.control_stroke_bottom);
        for (i, (_, name)) in LANGUAGES.iter().enumerate() {
            let row = RectF::new(
                list.x + inset,
                list.y + inset + item_h * i as f32,
                list.w - inset * 2.0,
                item_h,
            );
            let hot = i == self.lang_hot;
            let hc = p.kind == ThemeKind::HighContrast;
            if hot {
                let fill = if hc { p.accent } else { p.divider };
                painter.fill(row.inflate(-1.0), self.px(BTN_RADIUS_DIP), fill);
            }
            if i == lang::current() {
                let bar_h = item_h * 0.5;
                painter.fill(
                    RectF::new(row.x + 1.0, row.y + (item_h - bar_h) / 2.0, self.px(3.0), bar_h),
                    self.px(1.5),
                    if hot && hc { p.on_accent } else { p.accent },
                );
            }
            painter.text(TextOp {
                font: fonts.languages[i],
                text: fluent::wide(name),
                rect: RectF::new(row.x + self.px(12.0), row.y, row.w - self.px(24.0), item_h).to_rect(),
                color: if hot && hc { p.on_accent } else { p.text },
                flags: DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                clip: None,
                single: false,
            });
            scene.controls.push(ControlBox {
                id: ControlId::LangItem(i as u8),
                rect: row,
                enabled: true,
            });
            scene.say(|| Item::Language { index: i as u8, rect: row });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_card(
        &self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        y: f32,
        w: f32,
        text: &str,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> f32 {
        let inner_w = (w - self.px(28.0)).max(1.0);
        let th = measure_height(dc, font, text, inner_w.round() as i32) as f32;
        let card = RectF::new(x, y, w, th + self.px(20.0));
        scene.say_text(TextKey::Intro, card, text, Speech::WithPage);
        painter.fill(card, self.px(CARD_RADIUS_DIP), p.card);
        painter.stroke(card, self.px(CARD_RADIUS_DIP), 1.0, p.card_stroke);
        painter.text(TextOp {
            font,
            text: wide(text),
            rect: RectF::new(x + self.px(14.0), y + self.px(10.0), inner_w, th).to_rect(),
            color: p.text,
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });
        y + card.h + self.px(12.0)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_choose(
        &self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        top: f32,
        w: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
        f_strong: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let mut y = top;
        if let Some(version) = &self.installed_version {
            let text = strings::choose_installed(version, &self.ctx.install_dir);
            y = self.draw_text_card(dc, x, y, w, &text, scene, painter, p, f_body);
        } else if self.model.data_only {
            let text = strings::choose_data_only(&self.ctx.home);
            y = self.draw_text_card(dc, x, y, w, &text, scene, painter, p, f_body);
        }
        let (full, full_desc, remove, remove_desc) = if self.model.data_only {
            (
                strings::CHOOSE_INSTALL,
                strings::CHOOSE_INSTALL_DESC,
                strings::CHOOSE_DELETE_DATA,
                strings::CHOOSE_DELETE_DATA_DESC,
            )
        } else {
            (
                strings::CHOOSE_FULL,
                strings::CHOOSE_FULL_DESC,
                strings::BTN_UNINSTALL,
                strings::CHOOSE_UNINSTALL_DESC,
            )
        };
        let upgrade = strings::choose_upgrade_label(self.incoming_version.as_deref().unwrap_or(""));
        let rows = [
            (StartChoice::Upgrade, ControlId::StartUpgrade, upgrade.as_str(), strings::CHOOSE_UPGRADE_DESC),
            (StartChoice::Full, ControlId::StartFull, full, full_desc),
            (StartChoice::Uninstall, ControlId::StartUninstall, remove, remove_desc),
        ];
        for (start, id, title, desc) in rows {
            if start == StartChoice::Upgrade && !self.model.can_upgrade {
                continue;
            }
            y = self.draw_radio_card(
                dc,
                id,
                x,
                y,
                w,
                title,
                desc,
                self.model.start == start,
                true,
                scene,
                painter,
                p,
                f_strong,
                f_caption,
            ) + self.px(8.0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_licence(
        &mut self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        top: f32,
        bottom: f32,
        w: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
        f_icons: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let mut y = top;
        let welcome_h = measure_height(dc, f_body, strings::LICENCE_WELCOME, w.round() as i32) as f32;
        painter.text(TextOp {
            font: f_body,
            text: wide(strings::LICENCE_WELCOME),
            rect: RectF::new(x, y, w, welcome_h).to_rect(),
            color: p.text,
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });
        scene.say_text(TextKey::Intro, RectF::new(x, y, w, welcome_h), strings::LICENCE_WELCOME, Speech::WithPage);
        y += welcome_h + self.px(12.0);

        let third_h =
            measure_height(dc, f_caption, strings::LICENCE_THIRD_PARTY, w.round() as i32) as f32;
        let check_h = self.px(24.0);
        let box_bottom = (bottom - self.px(16.0) - check_h - self.px(8.0) - third_h - self.px(10.0))
            .max(y + self.px(60.0));
        let card = RectF::new(x, y, w, box_bottom - y);
        let text = self.licence_text.clone();
        self.build_scroll_card(
            PageId::Licence,
            ControlId::LicenceScroll,
            card,
            &text,
            scene,
            painter,
            p,
            f_caption,
        );

        let third_y = box_bottom + self.px(8.0);
        painter.text(TextOp {
            font: f_caption,
            text: wide(strings::LICENCE_THIRD_PARTY),
            rect: RectF::new(x, third_y, w, third_h).to_rect(),
            color: p.text2,
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });

        scene.say_text(TextKey::Note, RectF::new(x, third_y, w, third_h), strings::LICENCE_THIRD_PARTY, Speech::WithPage);
        let check_y = third_y + third_h + self.px(10.0);
        self.draw_checkbox(
            dc,
            ControlId::LicenceAccept,
            RectF::new(x, check_y, w, check_h),
            strings::LICENCE_ACCEPT,
            self.model.licence_accepted,
            self.model.licence_found,
            scene,
            painter,
            p,
            f_body,
            f_icons,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn build_syscheck(
        &mut self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        top: f32,
        bottom: f32,
        w: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_strong: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let mut y = top;
        y = self.draw_radio_card(
            dc,
            ControlId::EditionFull,
            x,
            y,
            w,
            strings::SYSCHECK_EDITION_FULL,
            strings::SYSCHECK_EDITION_FULL_DESC,
            self.model.edition == Edition::Full,
            self.model.full_edition_enabled(),
            scene,
            painter,
            p,
            f_strong,
            f_caption,
        );
        y += self.px(8.0);
        y = self.draw_radio_card(
            dc,
            ControlId::EditionLite,
            x,
            y,
            w,
            strings::SYSCHECK_EDITION_LITE,
            strings::SYSCHECK_EDITION_LITE_DESC,
            self.model.edition == Edition::Lite,
            self.model.lite_edition_enabled(),
            scene,
            painter,
            p,
            f_strong,
            f_caption,
        );

        let note = if self.model.install_choice == InstallChoice::Refuse {
            unsupported_windows_message(self.windows_build)
        } else if self.model.edition_locked {
            strings::SYSCHECK_EDITION_KEPT.to_string()
        } else if self.model.install_choice == InstallChoice::LiteOnly {
            strings::SYSCHECK_FULL_NEEDS_WIN11.to_string()
        } else if self.model.upgrade || self.model.installed {
            strings::UPGRADE_EDITION_NOTE.to_string()
        } else {
            String::new()
        };
        if !note.is_empty() {
            y += self.px(10.0);
            let nh = measure_height(dc, f_caption, &note, w.round() as i32) as f32;
            scene.say_text(TextKey::Note, RectF::new(x, y, w, nh), &note, Speech::WithPage);
            painter.text(TextOp {
                font: f_caption,
                text: wide(&note),
                rect: RectF::new(x, y, w, nh).to_rect(),
                color: p.text2,
                flags: DT_LEFT | DT_WORDBREAK,
                clip: None,
                single: false,
            });
            y += nh;
        }

        let can_install = self.model.install_choice != InstallChoice::Refuse;
        if let Some(warn_text) = strings::syscheck_warning(&self.hw_issues, can_install) {
            y += self.px(14.0);
            let avail_h = (bottom - self.px(12.0) - y).max(self.px(56.0));
            let card = RectF::new(x, y, w, avail_h);
            self.build_caution_scroll_card(
                PageId::SystemCheck,
                ControlId::SyscheckScroll,
                card,
                &warn_text,
                scene,
                painter,
                p,
                f_caption,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_models(
        &mut self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        top: f32,
        _bottom: f32,
        w: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        _f_body: windows::Win32::Graphics::Gdi::HFONT,
        f_strong: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let mut y = top;
        let cat = self.catalog.as_ref();
        let planned = self.planned_for();
        let lite = self.model.edition == Edition::Lite;
        let selected_id = models_radio_for(self.model.model_mode, self.model.edition);

        let full_title = if lite {
            strings::lite_models_radio_label(cat, planned)
        } else {
            strings::model_mode_radio_label(ModelMode::Full, cat, planned)
        };
        let full_desc = if lite {
            strings::LITE_MODELS_DESC
        } else {
            strings::model_mode_description(ModelMode::Full)
        };
        y = self.draw_radio_card(
            dc,
            ControlId::ModelsFull,
            x,
            y,
            w,
            &full_title,
            full_desc,
            selected_id == IDC_MODELS_FULL,
            true,
            scene,
            painter,
            p,
            f_strong,
            f_caption,
        );
        y += self.px(8.0);

        if !lite {
            let min_title = strings::model_mode_radio_label(ModelMode::Minimal, cat, planned);
            y = self.draw_radio_card(
                dc,
                ControlId::ModelsMinimal,
                x,
                y,
                w,
                &min_title,
                strings::model_mode_description(ModelMode::Minimal),
                selected_id == IDC_MODELS_MINIMAL,
                true,
                scene,
                painter,
                p,
                f_strong,
                f_caption,
            );
            y += self.px(8.0);
        }

        let later_title = strings::model_mode_radio_label(ModelMode::Later, cat, planned);
        y = self.draw_radio_card(
            dc,
            ControlId::ModelsLater,
            x,
            y,
            w,
            &later_title,
            strings::model_mode_description(ModelMode::Later),
            selected_id == IDC_MODELS_LATER,
            true,
            scene,
            painter,
            p,
            f_strong,
            f_caption,
        );
        y += self.px(12.0);

        let note = self.models_note();
        let nh = measure_height(dc, f_caption, &note, w.round() as i32) as f32;
        let speech = if self.model.action == Action::Modify {
            Speech::Change
        } else {
            Speech::WithPage
        };
        scene.say_text(TextKey::Note, RectF::new(x, y, w, nh), &note, speech);
        painter.text(TextOp {
            font: f_caption,
            text: wide(&note),
            rect: RectF::new(x, y, w, nh).to_rect(),
            color: p.text2,
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn build_ready(
        &mut self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        top: f32,
        _bottom: f32,
        w: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
        f_strong: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
        f_icons: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let mut y = top;
        let models_dir = resolve_models_dir(&self.ctx.home);
        let rows = [
            (
                strings::READY_INSTALL_LABEL,
                self.ctx.install_dir.to_string_lossy().into_owned(),
            ),
            (
                strings::READY_DATA_LABEL,
                self.ctx.home.to_string_lossy().into_owned(),
            ),
            (
                strings::READY_MODELS_LABEL,
                models_dir.to_string_lossy().into_owned(),
            ),
        ];

        let inner_x = x + self.px(16.0);
        let inner_w = (w - self.px(32.0)).max(1.0);
        let mut heights = Vec::with_capacity(rows.len());
        let mut total_h = 0.0f32;
        for (label, value) in &rows {
            let lh = measure_height(dc, f_strong, label, inner_w.round() as i32) as f32;
            let vh = measure_height(dc, f_caption, value, inner_w.round() as i32) as f32;
            let rh = self.px(12.0) + lh + self.px(2.0) + vh + self.px(12.0);
            heights.push((lh, vh, rh));
            total_h += rh;
        }
        let card = RectF::new(x, y, w, total_h);
        painter.fill(card, self.px(CARD_RADIUS_DIP), p.card);
        painter.stroke(card, self.px(CARD_RADIUS_DIP), 1.0, p.card_stroke);

        let mut ry = y;
        for (i, ((label, value), (lh, vh, rh))) in rows.iter().zip(heights.iter()).enumerate() {
            if i > 0 {
                painter.fill(
                    RectF::new(x + self.px(12.0), ry, w - self.px(24.0), 1.0),
                    0.0,
                    p.divider,
                );
            }
            painter.text(TextOp {
                font: f_strong,
                text: wide(label),
                rect: RectF::new(inner_x, ry + self.px(12.0), inner_w, *lh).to_rect(),
                color: p.text,
                flags: DT_LEFT | DT_WORDBREAK,
                clip: None,
                single: false,
            });
            painter.text(TextOp {
                font: f_caption,
                text: wide(value),
                rect: RectF::new(
                    inner_x,
                    ry + self.px(12.0) + *lh + self.px(2.0),
                    inner_w,
                    *vh,
                )
                .to_rect(),
                color: p.text2,
                flags: DT_LEFT | DT_WORDBREAK,
                clip: None,
                single: false,
            });
            let key = [TextKey::Row0, TextKey::Row1, TextKey::Row2][i];
            scene.say(|| Item::Text {
                key,
                rect: RectF::new(inner_x, ry, inner_w, *rh),
                text: format!("{} {value}", t(label)),
                speech: Speech::WithPage,
            });
            ry += *rh;
        }
        y += card.h + self.px(14.0);

        let summary = self.ready_summary();
        let sh = measure_height(dc, f_body, &summary, w.round() as i32) as f32;
        painter.text(TextOp {
            font: f_body,
            text: wide(&summary),
            rect: RectF::new(x, y, w, sh).to_rect(),
            color: p.text,
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });
        scene.say_text(TextKey::Status, RectF::new(x, y, w, sh), &summary, Speech::Change);
        y += sh + self.px(14.0);

        self.draw_checkbox(
            dc,
            ControlId::ReadyStart,
            RectF::new(x, y, w, self.px(24.0)),
            strings::READY_START_CHECK,
            self.model.start_after,
            true,
            scene,
            painter,
            p,
            f_body,
            f_icons,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn build_uninstall(
        &mut self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        top: f32,
        _bottom: f32,
        w: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
        f_strong: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
        f_icons: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let mut y = top;
        let elsewhere = self
            .models_outside
            .get_or_init(|| crate::install::models_outside(&self.ctx.home))
            .clone();
        if !self.model.deletes_only_data() {
            let keep_label = strings::uninstall_keep_label(&self.ctx.home, elsewhere.as_deref());
            y = self.draw_radio_card(
                dc,
                ControlId::UninstallKeep,
                x,
                y,
                w,
                &keep_label,
                "",
                !self.model.delete_data,
                true,
                scene,
                painter,
                p,
                f_strong,
                f_caption,
            );
            y += self.px(8.0);
        }
        y = self.draw_radio_card(
            dc,
            ControlId::UninstallKeepModels,
            x,
            y,
            w,
            strings::UNINSTALL_KEEP_MODELS,
            "",
            self.model.delete_data && self.model.keep_models,
            true,
            scene,
            painter,
            p,
            f_strong,
            f_caption,
        );
        y += self.px(8.0);
        y = self.draw_radio_card(
            dc,
            ControlId::UninstallDelete,
            x,
            y,
            w,
            strings::UNINSTALL_DELETE,
            "",
            self.model.delete_data && !self.model.keep_models,
            true,
            scene,
            painter,
            p,
            f_strong,
            f_caption,
        );

        if self.model.show_delete_warning() {
            y += self.px(14.0);
            let warn = &strings::uninstall_warning(self.model.keep_models, elsewhere.as_deref());
            let inner_w = (w - self.px(28.0)).max(1.0);
            let wh = measure_height(dc, f_body, warn, inner_w.round() as i32) as f32;
            let card = RectF::new(x, y, w, wh + self.px(20.0));
            painter.fill(card, self.px(CARD_RADIUS_DIP), p.caution_bg);
            painter.stroke(card, self.px(CARD_RADIUS_DIP), 1.0, p.card_stroke);
            painter.text(TextOp {
                font: f_body,
                text: wide(warn),
                rect: RectF::new(x + self.px(14.0), y + self.px(10.0), inner_w, wh).to_rect(),
                color: p.text,
                flags: DT_LEFT | DT_WORDBREAK,
                clip: None,
                single: false,
            });
            scene.say_text(TextKey::Warning, card, warn, Speech::Change);
            y += card.h + self.px(12.0);
            self.draw_checkbox(
                dc,
                ControlId::UninstallUnderstand,
                RectF::new(x, y, w, self.px(24.0)),
                strings::UNINSTALL_UNDERSTAND,
                self.model.delete_understood,
                true,
                scene,
                painter,
                p,
                f_body,
                f_icons,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_progress(
        &mut self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        top: f32,
        bottom: f32,
        w: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
        f_strong: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let mut y = top;
        let status = if self.progress_status.is_empty() {
            strings::step_label(Step::Verifying)
        } else {
            &self.progress_status
        };
        let sh = measure_height(dc, f_body, status, w.round() as i32) as f32;
        painter.text(TextOp {
            font: f_body,
            text: wide(status),
            rect: RectF::new(x, y, w, sh).to_rect(),
            color: p.text,
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });
        scene.say_text(TextKey::Status, RectF::new(x, y, w, sh), status, Speech::Change);
        y += sh + self.px(12.0);

        let bar_h = self.px(6.0).max(4.0);
        let track = RectF::new(x, y, w, bar_h);
        let radius = bar_h / 2.0;
        painter.fill(track, radius, p.control_stroke_bottom);
        scene.say(|| Item::Progress {
            rect: track,
            percent: (!self.progress_marquee).then_some(self.progress_pos.min(1000) / 10),
        });
        if self.progress_marquee {
            let seg_w = w * 0.28;
            let phase = if self.reduced_motion {
                0.36
            } else {
                self.marquee_phase
            };
            let raw_x = x - seg_w + (w + seg_w) * phase;
            let clipped_x = raw_x.max(x);
            let clipped_r = (raw_x + seg_w).min(x + w);
            if clipped_r > clipped_x {
                painter.fill(
                    RectF::new(clipped_x, y, clipped_r - clipped_x, bar_h),
                    radius,
                    p.accent,
                );
            }
        } else {
            let frac = (self.progress_pos.min(1000) as f32) / 1000.0;
            if frac > 0.0 {
                painter.fill(
                    RectF::new(x, y, (w * frac).max(bar_h), bar_h),
                    radius,
                    p.accent,
                );
            }
        }
        y += bar_h + self.px(8.0);

        let detail_h = self.px(18.0);
        if !self.progress_detail.is_empty() {
            scene.say_text(TextKey::Detail, RectF::new(x, y, w, detail_h), &self.progress_detail, Speech::Quiet);
            painter.text(TextOp {
                font: f_caption,
                text: wide(&self.progress_detail),
                rect: RectF::new(x, y, w, detail_h).to_rect(),
                color: p.text2,
                flags: DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                clip: None,
                single: false,
            });
        }
        y += detail_h + self.px(12.0);

        if let Some(tour) = self.tour.as_ref()
            && tour.visible
        {
            let avail_h = (bottom - self.px(14.0) - y).max(self.px(120.0));
            let card = RectF::new(x, y, w, avail_h);
            painter.fill(card, self.px(CARD_RADIUS_DIP), p.card);
            painter.stroke(card, self.px(CARD_RADIUS_DIP), 1.0, p.card_stroke);

            let pad_in = self.px(14.0);
            let max_img_w = ((w - pad_in * 3.0) * 0.64).max(self.px(120.0));
            let max_img_h = (avail_h - pad_in * 2.0).max(self.px(80.0));
            let img_h = max_img_h.min(max_img_w * 9.0 / 16.0);
            let img_w = (img_h * 16.0 / 9.0).min(max_img_w);
            let slide = tour.slide();
            let mut tx = x + pad_in;
            if slide.image.is_some() {
                let img_y = y + (avail_h - img_h) / 2.0;
                let img_rect = RectF::new(tx, img_y, img_w, img_h);
                painter.fill(img_rect.inflate(1.0), self.px(4.0), p.card_stroke);
                scene.tour_image = Some(img_rect);
                scene.say_text(TextKey::SlideImage, img_rect, &slide.alt, Speech::Quiet);
                tx += pad_in + img_w;
            }
            let tw = (x + w - pad_in - tx).max(1.0);
            let th = measure_height(dc, f_strong, &slide.title, tw.round() as i32) as f32;
            painter.text(TextOp {
                font: f_strong,
                text: wide(&slide.title),
                rect: RectF::new(tx, y + pad_in, tw, th).to_rect(),
                color: p.text,
                flags: DT_LEFT | DT_WORDBREAK,
                clip: None,
                single: false,
            });
            scene.say_text(TextKey::SlideTitle, RectF::new(tx, y + pad_in, tw, th), &slide.title, Speech::Quiet);
            let counter = tour.counter();
            let ch = self.px(18.0);
            let cy = y + avail_h - pad_in - ch;
            let body_y = y + pad_in + th + self.px(8.0);
            let body_h = (cy - self.px(6.0) - body_y).max(1.0);
            scene.say_text(TextKey::SlideText, RectF::new(tx, body_y, tw, body_h), &slide.text, Speech::Quiet);
            scene.say_text(TextKey::SlideCounter, RectF::new(tx, cy, tw, ch), &counter, Speech::Quiet);
            painter.text(TextOp {
                font: f_caption,
                text: wide(&slide.text),
                rect: RectF::new(tx, body_y, tw, body_h).to_rect(),
                color: p.text2,
                flags: DT_LEFT | DT_WORDBREAK,
                clip: Some(RectF::new(tx, body_y, tw, body_h).to_rect()),
                single: false,
            });
            painter.text(TextOp {
                font: f_caption,
                text: wide(&counter),
                rect: RectF::new(tx, cy, tw, ch).to_rect(),
                color: p.text2,
                flags: DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                clip: None,
                single: false,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_finish(
        &mut self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: f32,
        top: f32,
        bottom: f32,
        w: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
        f_strong: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
        f_icons: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let Some(msg) = self.finish_message.clone() else {
            return;
        };
        let failed = msg.header == strings::FINISH_HEADER_ERROR;
        let (glyph, circle_bg, glyph_fg) = if failed && p.kind == ThemeKind::HighContrast {
            ("\u{E711}", p.text, p.bg)
        } else if failed {
            ("\u{E711}", Rgb::hex(0xc42b1c), Rgb::hex(0xffffff))
        } else if msg.header == strings::FINISH_HEADER_CANCELLED {
            ("\u{E7BA}", p.caution_bg, p.text)
        } else {
            ("\u{E73E}", p.accent, p.on_accent)
        };
        let icon_d = self.px(36.0);
        let text_x = x + self.px(16.0) + icon_d + self.px(14.0);
        let text_w = (x + w - self.px(16.0) - text_x).max(1.0);
        let sh = measure_height(dc, f_strong, &msg.summary, text_w.round() as i32) as f32;
        let card_h = (sh + self.px(32.0)).max(icon_d + self.px(28.0));
        let card = RectF::new(x, top, w, card_h);
        painter.fill(card, self.px(CARD_RADIUS_DIP), p.card);
        painter.stroke(card, self.px(CARD_RADIUS_DIP), 1.0, p.card_stroke);

        let icon_rect = RectF::new(
            x + self.px(16.0),
            top + (card_h - icon_d) / 2.0,
            icon_d,
            icon_d,
        );
        painter.fill(icon_rect, icon_d / 2.0, circle_bg);
        painter.text(TextOp {
            font: f_icons,
            text: wide(glyph),
            rect: icon_rect.inflate(-icon_d / 4.0).to_rect(),
            color: glyph_fg,
            flags: DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            clip: None,
            single: false,
        });
        painter.text(TextOp {
            font: f_strong,
            text: wide(&msg.summary),
            rect: RectF::new(text_x, top + (card_h - sh) / 2.0, text_w, sh).to_rect(),
            color: p.text,
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });

        scene.say_text(
            TextKey::Status,
            card,
            &msg.summary,
            if failed { Speech::Alert } else { Speech::Change },
        );
        let y = top + card_h + self.px(14.0);
        if !msg.detail.is_empty() {
            let avail_h = (bottom - self.px(14.0) - y).max(self.px(48.0));
            let needed = measure_height(dc, f_body, &msg.detail, w.round() as i32) as f32;
            if needed > avail_h {
                self.build_scroll_card(
                    PageId::Finish,
                    ControlId::FinishScroll,
                    RectF::new(x, y, w, avail_h),
                    &msg.detail,
                    scene,
                    painter,
                    p,
                    f_caption,
                );
            } else {
                scene.say_text(TextKey::Detail, RectF::new(x, y, w, needed), &msg.detail, Speech::Change);
                painter.text(TextOp {
                    font: f_body,
                    text: wide(&msg.detail),
                    rect: RectF::new(x, y, w, needed).to_rect(),
                    color: p.text2,
                    flags: DT_LEFT | DT_WORDBREAK,
                    clip: None,
                    single: false,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_footer(
        &self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        fw: f32,
        footer_y: f32,
        footer_h: f32,
        pad: f32,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let buttons = self.buttons();
        let btn_h = self.px(BTN_H_DIP);
        let btn_y = footer_y + (footer_h - btn_h) / 2.0;
        let gap = self.px(BTN_GAP_DIP);

        if self.page_index == 0 && p.kind != ThemeKind::HighContrast {
            let label = if p.kind == ThemeKind::Dark {
                strings::BTN_LIGHT_THEME
            } else {
                strings::BTN_DARK_THEME
            };
            let tw = measure_width(dc, f_body, label) as f32 + self.px(36.0);
            let rect = RectF::new(pad, btn_y, tw.max(self.px(BTN_MIN_W_DIP)), btn_h);
            self.draw_button(ControlId::ThemeToggle, rect, label, true, false, scene, painter, p, f_body);
        }

        let mut specs: Vec<(ControlId, &str, bool, bool)> = Vec::new();
        if buttons.back {
            specs.push((ControlId::Back, strings::BTN_BACK, true, false));
        }
        if buttons.finish {
            specs.push((ControlId::Finish, strings::BTN_FINISH, true, true));
        } else if self.page() != PageId::Progress {
            let label = buttons.next_label.unwrap_or(strings::BTN_NEXT);
            specs.push((ControlId::Next, label, buttons.next, true));
        }
        if !buttons.finish {
            let label = buttons.cancel_label.unwrap_or(strings::BTN_CANCEL);
            let enabled = buttons.cancel && !self.cancel_pending;
            specs.push((ControlId::Cancel, label, enabled, false));
        }

        let widths: Vec<f32> = specs
            .iter()
            .map(|(_, label, _, _)| {
                let tw = measure_width(dc, f_body, label) as f32;
                (tw + self.px(36.0)).max(self.px(BTN_MIN_W_DIP))
            })
            .collect();
        let total_w: f32 = widths.iter().sum::<f32>() + gap * specs.len().saturating_sub(1) as f32;
        let mut bx = (fw - pad - total_w).max(pad);
        for ((id, label, enabled, primary), bw) in specs.into_iter().zip(widths) {
            let rect = RectF::new(bx, btn_y, bw, btn_h);
            self.draw_button(id, rect, label, enabled, primary, scene, painter, p, f_body);
            bx += bw + gap;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_button(
        &self,
        id: ControlId,
        rect: RectF,
        label: &str,
        enabled: bool,
        primary: bool,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let hot = enabled && self.hover == Some(id);
        let down = enabled && self.pressed == Some(id);
        let r = self.px(BTN_RADIUS_DIP);
        let (fill, fg, stroke) = if primary {
            let bg = if !enabled {
                p.accent_disabled
            } else if down {
                p.accent_pressed
            } else if hot {
                p.accent_hover
            } else {
                p.accent
            };
            let text = if enabled {
                p.on_accent
            } else {
                p.on_accent_disabled
            };
            (bg, text, bg)
        } else {
            let bg = if !enabled {
                p.control
            } else if down {
                p.control_pressed
            } else if hot {
                p.control_hover
            } else {
                p.control
            };
            let text = if enabled { p.control_text } else { p.text_disabled };
            (bg, text, p.control_stroke_bottom)
        };
        painter.fill(rect, r, fill);
        if !primary {
            painter.stroke(rect, r, 1.0, stroke);
        } else if p.kind == ThemeKind::HighContrast {
            painter.stroke(rect, r, 1.0, p.strong_stroke);
        }
        if self.show_focus && self.focus == Some(id) && enabled {
            self.draw_focus_ring(rect, r, painter, p);
        }
        painter.text(TextOp {
            font: f_body,
            text: wide(label),
            rect: rect.to_rect(),
            color: fg,
            flags: DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            clip: None,
            single: false,
        });
        scene.controls.push(ControlBox {
            id,
            rect,
            enabled,
        });
        scene.say(|| Item::Button { id, rect, name: t(label).to_string(), enabled });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_radio_card(
        &self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        id: ControlId,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        desc: &str,
        checked: bool,
        enabled: bool,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_strong: windows::Win32::Graphics::Gdi::HFONT,
        f_caption: windows::Win32::Graphics::Gdi::HFONT,
    ) -> f32 {
        let radio_d = self.px(18.0);
        let pad_x = self.px(14.0);
        let pad_y = self.px(11.0);
        let text_x = x + pad_x + radio_d + self.px(12.0);
        let text_w = (x + w - pad_x - text_x).max(1.0);
        let th = measure_height(dc, f_strong, title, text_w.round() as i32) as f32;
        let dh = if desc.is_empty() {
            0.0
        } else {
            measure_height(dc, f_caption, desc, text_w.round() as i32) as f32
        };
        let gap = if dh > 0.0 { self.px(2.0) } else { 0.0 };
        let h = (pad_y * 2.0 + th + gap + dh).max(self.px(42.0));
        let card = RectF::new(x, y, w, h);

        let hot = enabled && self.hover == Some(id);
        let down = enabled && self.pressed == Some(id);
        let bg = if down {
            p.card_pressed
        } else if hot {
            p.card_hover
        } else {
            p.card
        };
        let r = self.px(CARD_RADIUS_DIP);
        painter.fill(card, r, bg);
        let border = if checked && enabled {
            p.accent
        } else {
            p.card_stroke
        };
        painter.stroke(card, r, if checked && enabled { 1.5 } else { 1.0 }, border);
        if self.show_focus && self.focus == Some(id) && enabled {
            self.draw_focus_ring(card, r, painter, p);
        }

        let cy = y + h / 2.0;
        let circle = RectF::new(x + pad_x, cy - radio_d / 2.0, radio_d, radio_d);
        if checked {
            let outer = if enabled { p.accent } else { p.accent_disabled };
            painter.fill(circle, radio_d / 2.0, outer);
            let dot_d = self.px(8.0);
            let dot = RectF::new(
                circle.x + (radio_d - dot_d) / 2.0,
                circle.y + (radio_d - dot_d) / 2.0,
                dot_d,
                dot_d,
            );
            let inner = if enabled {
                p.on_accent
            } else {
                p.on_accent_disabled
            };
            painter.fill(dot, dot_d / 2.0, inner);
        } else {
            painter.fill(circle, radio_d / 2.0, p.control_alt);
            painter.stroke(
                circle,
                radio_d / 2.0,
                1.25,
                if enabled {
                    p.strong_stroke
                } else {
                    p.strong_stroke_disabled
                },
            );
        }

        let block_y = y + (h - (th + gap + dh)) / 2.0;
        painter.text(TextOp {
            font: f_strong,
            text: wide(title),
            rect: RectF::new(text_x, block_y, text_w, th).to_rect(),
            color: if enabled { p.text } else { p.text_disabled },
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });
        if dh > 0.0 {
            painter.text(TextOp {
                font: f_caption,
                text: wide(desc),
                rect: RectF::new(text_x, block_y + th + gap, text_w, dh).to_rect(),
                color: if enabled { p.text2 } else { p.text_disabled },
                flags: DT_LEFT | DT_WORDBREAK,
                clip: None,
                single: false,
            });
        }
        scene.controls.push(ControlBox {
            id,
            rect: card,
            enabled,
        });
        scene.say(|| Item::Radio {
            id,
            rect: card,
            name: t(title).to_string(),
            desc: t(desc).to_string(),
            checked,
            enabled,
        });
        y + h
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_checkbox(
        &self,
        dc: windows::Win32::Graphics::Gdi::HDC,
        id: ControlId,
        rect: RectF,
        label: &str,
        checked: bool,
        enabled: bool,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        f_body: windows::Win32::Graphics::Gdi::HFONT,
        f_icons: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let box_s = self.px(18.0);
        let box_rect = RectF::new(rect.x, rect.y + (rect.h - box_s) / 2.0, box_s, box_s);
        let br = self.px(3.5);
        let hot = enabled && self.hover == Some(id);
        let down = enabled && self.pressed == Some(id);

        if checked {
            let fill = if !enabled {
                p.accent_disabled
            } else if down {
                p.accent_pressed
            } else if hot {
                p.accent_hover
            } else {
                p.accent
            };
            painter.fill(box_rect, br, fill);
            painter.text(TextOp {
                font: f_icons,
                text: wide("\u{E73E}"),
                rect: box_rect.to_rect(),
                color: if enabled {
                    p.on_accent
                } else {
                    p.on_accent_disabled
                },
                flags: DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                clip: None,
                single: false,
            });
        } else {
            let fill = if down {
                p.control_pressed
            } else if hot {
                p.control_hover
            } else {
                p.control_alt
            };
            painter.fill(box_rect, br, fill);
            painter.stroke(
                box_rect,
                br,
                1.25,
                if enabled {
                    p.strong_stroke
                } else {
                    p.strong_stroke_disabled
                },
            );
        }
        if self.show_focus && self.focus == Some(id) && enabled {
            self.draw_focus_ring(rect.inflate(self.px(2.0)), br, painter, p);
        }
        let tx = rect.x + box_s + self.px(10.0);
        let tw = (rect.x + rect.w - tx).max(1.0);
        let th = measure_height(dc, f_body, label, tw.round() as i32) as f32;
        painter.text(TextOp {
            font: f_body,
            text: wide(label),
            rect: RectF::new(tx, rect.y + (rect.h - th) / 2.0, tw, th).to_rect(),
            color: if enabled { p.text } else { p.text_disabled },
            flags: DT_LEFT | DT_WORDBREAK,
            clip: None,
            single: false,
        });
        scene.controls.push(ControlBox {
            id,
            rect,
            enabled,
        });
        scene.say(|| Item::Check { id, rect, name: t(label).to_string(), checked, enabled });
    }

    #[allow(clippy::too_many_arguments)]
    fn build_scroll_card(
        &mut self,
        page: PageId,
        id: ControlId,
        card: RectF,
        text: &str,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        self.build_scroll_card_bg(page, id, card, text, p.card, scene, painter, p, font);
    }

    #[allow(clippy::too_many_arguments)]
    fn build_caution_scroll_card(
        &mut self,
        page: PageId,
        id: ControlId,
        card: RectF,
        text: &str,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        self.build_scroll_card_bg(page, id, card, text, p.caution_bg, scene, painter, p, font);
    }

    #[allow(clippy::too_many_arguments)]
    fn build_scroll_card_bg(
        &mut self,
        page: PageId,
        id: ControlId,
        card: RectF,
        text: &str,
        bg: Rgb,
        scene: &mut Scene,
        painter: &mut Painter,
        p: &Palette,
        font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        let r = self.px(CARD_RADIUS_DIP);
        painter.fill(card, r, bg);
        painter.stroke(card, r, 1.0, p.card_stroke);
        if self.show_focus && self.focus == Some(id) {
            self.draw_focus_ring(card, r, painter, p);
        }

        let pad_in = self.px(12.0);
        let scroll_w = self.px(SCROLL_W_DIP);
        let view_x = card.x + pad_in;
        let view_y = card.y + pad_in;
        let view_h = (card.h - pad_in * 2.0).max(1.0);
        let view_w = (card.w - pad_in * 2.0 - scroll_w).max(1.0);
        self.ensure_wrapped(page, t(text), view_w.round() as i32, font);

        let (line_h, total_lines) = match self.wrapped.as_ref() {
            Some(c) => (c.line_h.max(1), c.lines.len()),
            None => (16, 0),
        };
        let total_h = (total_lines as i32).saturating_mul(line_h);
        let max_scroll = (total_h - view_h.round() as i32).max(0);
        if self.scroll_y > max_scroll {
            self.scroll_y = max_scroll;
        }
        let first = (self.scroll_y / line_h).max(0) as usize;
        let visible_count = (view_h.ceil() as i32 / line_h) as usize + 2;
        let clip_rc = RectF::new(view_x, view_y, view_w, view_h).to_rect();

        if let Some(cache) = self.wrapped.as_ref() {
            for (idx, line) in cache
                .lines
                .iter()
                .enumerate()
                .skip(first)
                .take(visible_count)
            {
                if line.is_empty() {
                    continue;
                }
                let ly = view_y.round() as i32 + (idx as i32 * line_h - self.scroll_y);
                painter.text(TextOp {
                    font,
                    text: line.clone(),
                    rect: RECT {
                        left: view_x.round() as i32,
                        top: ly,
                        right: (view_x + view_w).round() as i32,
                        bottom: ly + line_h,
                    },
                    color: p.text,
                    flags: DT_LEFT | DT_SINGLELINE,
                    clip: Some(clip_rc),
                    single: true,
                });
            }
        }

        let track = RectF::new(
            card.x + card.w - scroll_w - self.px(4.0),
            view_y,
            scroll_w,
            view_h,
        );
        let thumb_h = if max_scroll > 0 {
            (view_h * (view_h / total_h.max(1) as f32))
                .max(self.px(24.0))
                .min(view_h)
        } else {
            view_h
        };
        let thumb_y = if max_scroll > 0 {
            view_y + (view_h - thumb_h) * (self.scroll_y as f32 / max_scroll as f32)
        } else {
            view_y
        };
        let thumb_w = self.px(5.0).max(3.0);
        let thumb = RectF::new(
            track.x + (track.w - thumb_w) / 2.0,
            thumb_y,
            thumb_w,
            thumb_h,
        );
        if max_scroll > 0 {
            painter.fill(thumb, thumb_w / 2.0, p.scroll_thumb);
        }
        scene.scroll = Some(ScrollLayout {
            id,
            viewport: RectF::new(view_x, view_y, view_w, view_h),
            track,
            thumb,
            max_scroll,
        });
        scene.controls.push(ControlBox {
            id,
            rect: card,
            enabled: true,
        });
        let name = match page {
            PageId::Licence => strings::LICENCE_HEADER,
            PageId::SystemCheck => strings::SYSCHECK_HEADER,
            _ => self.header_text(),
        };
        scene.say(|| Item::Document {
            id,
            rect: card,
            view: RectF::new(view_x, view_y, view_w, view_h),
            track,
            name: t(name).to_string(),
            text: t(text).to_string(),
            max_scroll,
            spoken: page != PageId::Licence,
        });
    }

    fn draw_focus_ring(&self, rect: RectF, radius: f32, painter: &mut Painter, p: &Palette) {
        painter.stroke(rect.inflate(1.5), radius + 1.5, 2.0, p.focus_outer);
        painter.stroke(rect.inflate(0.5), radius + 0.5, 1.0, p.focus_inner);
    }
}

pub fn run_wizard(ctx: Ctx, args: CliArgs) -> i32 {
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
    let (hw_issues, hardware_warns) = match (&probed, args.action) {
        (Some(hw), Action::Install) => {
            let verdict = hwcheck::evaluate(hw);
            log_line(&ctx.home, &verdict.log_line(hw));
            let weak = verdict.is_weak();
            (verdict.issues, weak)
        }
        _ => (Vec::new(), false),
    };
    let planned = probed
        .as_ref()
        .map(|hw| {
            let models_dir = resolve_models_dir(&ctx.home);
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
    let fresh_install =
        installed_version.is_none() && crate::edition::kept_data_edition(&ctx).is_none();
    let first_language = lang::index_of(lang::initial_code(&ctx.home));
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
        lang::set_current(first_language);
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
        lang::set_current(first_language);
        crate::cli::show_message(&strings::error_summary(&e), MB_OK | MB_ICONERROR);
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

    lang::set_current(first_language);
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
        installed: args.action == Action::Install && installed_version.is_some(),
        kept_data: args.action == Action::Install
            && installed_version.is_none()
            && !fresh_install
            && !ctx.install_dir.exists(),
        data_only: args.action == Action::Install
            && installed_version.is_none()
            && crate::edition::only_data_left(&ctx),
    });
    let system_check = show_system_check(args.action, fresh_install, hardware_warns, choice);
    let page_ids = match args.action {
        Action::Install => model.pages_from_start(system_check),
        action => pages_for(action, system_check),
    };

    let (palette, reduced_motion) = fluent::current(&ctx.home, windows_build, None);
    let mut app = Box::new(FluentApp {
        hwnd: HWND::default(),
        ctx,
        models_outside: std::cell::OnceCell::new(),
        exe,
        allow_downgrade: args.allow_downgrade,
        licence_text,
        catalog,
        dev_catalog,
        planned,
        remaining: None,
        model,
        page_ids,
        page_index: 0,
        system_check,
        first_language,
        lang_open: false,
        lang_hot: first_language,
        picked_dark: None,
        gate: Arc::new(CancelGate::new()),
        bytes_done: Arc::new(AtomicU64::new(0)),
        bytes_total: Arc::new(AtomicU64::new(0)),
        download_start: None,
        worker_started: false,
        worker_handle: None,
        finish_message: None,
        exit_code: exit_code::CANCELLED,
        hw_issues,
        windows_build,
        installed_version,
        incoming_version,
        tour: None,
        progress_status: String::new(),
        progress_detail: String::new(),
        progress_pos: 0,
        progress_marquee: false,
        marquee_phase: 0.0,
        marquee_timer_on: false,
        tour_timer_on: false,
        cancel_pending: false,
        dpi: 96,
        text_scale: 1.0,
        palette,
        reduced_motion,
        fonts: None,
        canvas: None,
        scene: Scene::default(),
        wrapped: None,
        scroll_y: 0,
        wheel_rest: 0,
        drag_thumb: None,
        hover: None,
        pressed: None,
        focus: None,
        show_focus: false,
        tracking_mouse: false,
        access: Access::default(),
    });
    app.focus = app.default_focus();

    let Some(hinstance) = register_class() else {
        return exit_code::OTHER;
    };

    // SAFETY: GetDpiForSystem queries the primary system DPI without preconditions.
    let sys_dpi = unsafe { GetDpiForSystem() }.max(96);
    let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
    let title_w = to_wide_nul(strings::window_title());
    app.text_scale = wanted_text_scale(sys_dpi, work_area(cursor_monitor()));
    let scale = sys_dpi as f32 / 96.0 * app.text_scale;
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: (BASE_W_DIP * scale).round() as i32,
        bottom: (BASE_H_DIP * scale).round() as i32,
    };
    // SAFETY: rc is a live stack RECT matching the window style passed to AdjustWindowRectExForDpi.
    let _ = unsafe { AdjustWindowRectExForDpi(&mut rc, style, false, WINDOW_EX_STYLE(0), sys_dpi) };
    let (win_w, win_h) = (rc.right - rc.left, rc.bottom - rc.top);
    let (x, y) = centered_origin(win_w, win_h);

    let app_ptr = (&mut *app as *mut FluentApp) as *const c_void;
    // SAFETY: CLASS_NAME, title_w, hinstance, and boxed app stay alive for the entire window lifetime and message loop.
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            PCWSTR(title_w.as_ptr()),
            style,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance),
            Some(app_ptr),
        )
    }) else {
        return exit_code::OTHER;
    };
    app.hwnd = hwnd;
    app.access.connect(hwnd);

    // SAFETY: GetDpiForWindow returns the monitor DPI of the newly created window.
    let actual_dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    app.dpi = actual_dpi;
    if actual_dpi != sys_dpi {
        app.text_scale = wanted_text_scale(actual_dpi, work_area(cursor_monitor()));
    }
    app.rebuild_fonts();
    set_window_icons(hwnd, hinstance, actual_dpi);
    fluent::apply_window(hwnd, &app.palette, app.windows_build);

    if actual_dpi != sys_dpi {
        let s2 = app.scale();
        let mut r2 = RECT {
            left: 0,
            top: 0,
            right: (BASE_W_DIP * s2).round() as i32,
            bottom: (BASE_H_DIP * s2).round() as i32,
        };
        // SAFETY: r2 is a valid stack RECT adjusted for actual_dpi.
        let _ = unsafe {
            AdjustWindowRectExForDpi(&mut r2, style, false, WINDOW_EX_STYLE(0), actual_dpi)
        };
        let (nw, nh) = (r2.right - r2.left, r2.bottom - r2.top);
        let (nx, ny) = centered_origin(nw, nh);
        // SAFETY: hwnd is live and repositioned on the UI thread.
        unsafe {
            let _ = SetWindowPos(hwnd, None, nx, ny, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    // SAFETY: hwnd is the newly created Setup window on the UI thread.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = UpdateWindow(hwnd);
    }

    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid stack MSG struct drained on the UI thread.
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        // SAFETY: msg came from GetMessageW above and is dispatched synchronously on this UI thread.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if let Some(handle) = app.worker_handle.take() {
        let _ = handle.join();
    }
    app.exit_code
}

fn centered_origin(w: i32, h: i32) -> (i32, i32) {
    centered_in(work_area(cursor_monitor()), w, h)
}

fn centered_in(room: Option<RECT>, w: i32, h: i32) -> (i32, i32) {
    let Some(wa) = room else {
        return (100, 100);
    };
    let x = wa.left + ((wa.right - wa.left) - w) / 2;
    let y = wa.top + ((wa.bottom - wa.top) - h) / 2;
    (x.max(wa.left), y.max(wa.top))
}

fn register_class() -> Option<HINSTANCE> {
    // SAFETY: passing None returns the current module handle.
    let hinstance = match unsafe { GetModuleHandleW(None) } {
        Ok(m) => HINSTANCE::from(m),
        Err(_) => return None,
    };

    // SAFETY: static system cursor identifier; failure falls back to default cursor handle.
    let cursor: HCURSOR = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance,
        hCursor: cursor,
        hbrBackground: HBRUSH::default(),
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: wc is initialized with valid size, static class name, and live wnd_proc.
    unsafe {
        let _ = RegisterClassExW(&wc);
    }
    Some(hinstance)
}

fn cursor_monitor() -> HMONITOR {
    let mut pt = POINT::default();
    // SAFETY: pt is a valid stack POINT populated with the cursor position.
    let _ = unsafe { GetCursorPos(&mut pt) };
    // SAFETY: MonitorFromPoint always returns a valid HMONITOR with MONITOR_DEFAULTTOPRIMARY.
    unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY) }
}

fn work_area(mon: HMONITOR) -> Option<RECT> {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: mi.cbSize matches sizeof(MONITORINFO) and mon is valid.
    let ok = unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool();
    ok.then_some(mi.rcWork)
}

fn resized(size: (i32, i32), factor: f32) -> (i32, i32) {
    let of = |v: i32| (v as f32 * factor).round() as i32;
    (of(size.0), of(size.1))
}

fn wanted_text_scale(dpi: u32, room: Option<RECT>) -> f32 {
    let wanted = fluent::text_scale();
    let Some(room) = room else {
        return wanted;
    };
    let mut frame = RECT::default();
    let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
    // SAFETY: frame is a live stack RECT; the call only adds the frame of this window style to it.
    let _ = unsafe { AdjustWindowRectExForDpi(&mut frame, style, false, WINDOW_EX_STYLE(0), dpi) };
    let s = dpi as f32 / 96.0;
    fluent::fit_text_scale(
        wanted,
        (BASE_W_DIP * s, BASE_H_DIP * s),
        (
            room.right - room.left - (frame.right - frame.left),
            room.bottom - room.top - (frame.bottom - frame.top),
        ),
    )
}

fn set_window_icons(hwnd: HWND, hinstance: HINSTANCE, dpi: u32) {
    // SAFETY: queries standard icon dimensions for the window's DPI and assigns resource IDI_APP_ICON.
    unsafe {
        let big_w = GetSystemMetricsForDpi(SM_CXICON, dpi);
        let big_h = GetSystemMetricsForDpi(SM_CYICON, dpi);
        let sm_w = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
        let sm_h = GetSystemMetricsForDpi(SM_CYSMICON, dpi);
        if let Ok(h) = LoadImageW(
            Some(hinstance),
            make_int_resource(IDI_APP_ICON),
            IMAGE_ICON,
            big_w,
            big_h,
            LR_DEFAULTCOLOR | LR_SHARED,
        ) {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(HICON(h.0).0 as isize)),
            );
        }
        if let Ok(h) = LoadImageW(
            Some(hinstance),
            make_int_resource(IDI_APP_ICON),
            IMAGE_ICON,
            sm_w,
            sm_h,
            LR_DEFAULTCOLOR | LR_SHARED,
        ) {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(HICON(h.0).0 as isize)),
            );
        }
    }
}

unsafe fn app_from(hwnd: HWND) -> Option<&'static mut FluentApp> {
    // SAFETY: GWLP_USERDATA holds the boxed FluentApp pointer set during WM_NCCREATE for the message loop lifetime.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut FluentApp;
    // SAFETY: ptr is accessed exclusively on the UI thread while run_wizard keeps the Box alive.
    unsafe { ptr.as_mut() }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = lparam.0 as *const CREATESTRUCTW;
        if !cs.is_null() {
            // SAFETY: Win32 passes a valid CREATESTRUCTW pointer on WM_NCCREATE; lpCreateParams is the FluentApp pointer.
            let ptr = unsafe { (*cs).lpCreateParams as isize };
            // SAFETY: hwnd is being created on the UI thread and stores the FluentApp pointer in GWLP_USERDATA.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
            }
        }
    }
    match msg {
        WM_GETOBJECT => {
            if let Some(answer) = access::get_object(hwnd, wparam, lparam) {
                return answer;
            }
        }
        WM_SETFOCUS => access::window_focus(hwnd, true),
        WM_KILLFOCUS => access::window_focus(hwnd, false),
        _ => {}
    }
    access::enter();
    let answer = handle_message(hwnd, msg, wparam, lparam);
    access::leave(hwnd);
    answer
}

fn handle_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: app_from returns None before WM_NCCREATE and a valid mutable reference while the window lives.
    let Some(app) = (unsafe { app_from(hwnd) }) else {
        // SAFETY: forwards messages arriving before GWLP_USERDATA is initialized.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: hwnd is the live Setup window; BeginPaint and EndPaint are paired on WM_PAINT.
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            app.paint(hdc);
            // SAFETY: balances BeginPaint above.
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            app.invalidate();
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let mmi = lparam.0 as *mut MINMAXINFO;
            if !mmi.is_null() {
                let s = app.scale();
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: (MIN_W_DIP * s).round() as i32,
                    bottom: (MIN_H_DIP * s).round() as i32,
                };
                let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
                // SAFETY: rc is a live stack RECT adjusted for app.dpi.
                let _ = unsafe {
                    AdjustWindowRectExForDpi(&mut rc, style, false, WINDOW_EX_STYLE(0), app.dpi)
                };
                // SAFETY: hwnd is the live Setup window; the call only looks up its monitor.
                let room = work_area(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) });
                let (w, h) = room.map_or((i32::MAX, i32::MAX), |r| (r.right - r.left, r.bottom - r.top));
                // SAFETY: mmi points to a valid MINMAXINFO struct provided by Win32 for WM_GETMINMAXINFO.
                unsafe {
                    (*mmi).ptMinTrackSize.x = (rc.right - rc.left).min(w);
                    (*mmi).ptMinTrackSize.y = (rc.bottom - rc.top).min(h);
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = u32::from(loword(wparam.0)).max(96);
            app.dpi = new_dpi;
            let suggested = lparam.0 as *const RECT;
            // SAFETY: Win32 passes a valid suggested window RECT in lparam for WM_DPICHANGED.
            let suggested = (!suggested.is_null()).then(|| unsafe { *suggested });
            let before = app.text_scale;
            if let Some(r) = suggested {
                // SAFETY: r is a live stack RECT; the call only looks up its monitor.
                let room = work_area(unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTOPRIMARY) });
                app.text_scale = wanted_text_scale(new_dpi, room);
            }
            app.rebuild_fonts();
            app.canvas = None;
            if let Some(r) = suggested {
                let (w, h) = resized((r.right - r.left, r.bottom - r.top), app.text_scale / before);
                // SAFETY: hwnd is live and resized per WM_DPICHANGED suggestion.
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            app.invalidate();
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            app.refresh_text_scale();
            app.invalidate();
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            app.refresh_theme();
            app.refresh_text_scale();
            app.invalidate();
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if loword(lparam.0 as usize) == 1 {
                let id = if app.hover.is_some_and(|h| {
                    !matches!(
                        h,
                        ControlId::LicenceScroll
                            | ControlId::SyscheckScroll
                            | ControlId::FinishScroll
                    )
                }) {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                // SAFETY: loads a static system cursor and applies it for the client area.
                if let Ok(cur) = unsafe { LoadCursorW(None, id) } {
                    // SAFETY: cur is a valid shared system cursor handle.
                    unsafe {
                        SetCursor(Some(cur));
                    }
                    return LRESULT(1);
                }
            }
            // SAFETY: forwards non-client cursor hits to DefWindowProcW.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xffff) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
            app.on_mouse_move(x, y);
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            app.tracking_mouse = false;
            if app.hover.take().is_some() {
                app.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xffff) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
            app.on_mouse_down(x, y);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xffff) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
            app.on_mouse_up(x, y);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            app.drag_thumb = None;
            if app.pressed.take().is_some() {
                app.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16) as i16 as i32;
            app.scroll_by_wheel(delta);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            app.close_languages();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            app.on_key(loword(wparam.0));
            LRESULT(0)
        }
        WM_SYSKEYDOWN
            if loword(wparam.0) == VK_DOWN.0
                && (app.lang_open || app.focus == Some(ControlId::LangBox)) =>
        {
            if app.lang_open {
                app.close_languages();
            } else {
                app.open_languages();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == MARQUEE_TIMER => {
            if app.progress_marquee && !app.reduced_motion {
                app.marquee_phase = (app.marquee_phase + 0.022) % 1.0;
                app.repaint();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TOUR_TIMER => {
            if let Some(tour) = app.tour.as_mut() {
                let shown = tour.counter();
                if tour.on_timer() {
                    let turned = tour.counter() != shown;
                    app.repaint();
                    if turned {
                        app.access.changed();
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_STEP => {
            if let Some(step) = Step::from_u32(wparam.0 as u32) {
                app.on_step(step);
            }
            LRESULT(0)
        }
        WM_APP_BYTES => {
            app.on_bytes(wparam.0 as u32);
            LRESULT(0)
        }
        WM_APP_CHECKED => {
            app.invalidate();
            LRESULT(0)
        }
        access::WM_APP_ACCESS => {
            app.run_access_requests();
            LRESULT(0)
        }
        WM_APP_DONE => {
            // SAFETY: lparam carries the raw pointer allocated via Box::into_raw in spawn_worker and posted exactly once.
            let boxed = unsafe { Box::from_raw(lparam.0 as *mut Result<Outcome, InstallError>) };
            app.on_done(*boxed);
            LRESULT(0)
        }
        WM_CLOSE => {
            if app.page() == PageId::Progress {
                app.press_cancel();
                return LRESULT(0);
            }
            // SAFETY: hwnd is the live Setup window owned by this UI thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            app.stop_marquee_timer();
            app.stop_tour_timer();
            access::disconnect(hwnd, app);
            // SAFETY: clears GWLP_USERDATA before quitting so late messages never dereference a dropped FluentApp.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // SAFETY: forwards all unhandled messages to DefWindowProcW with original arguments.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn make_int_resource(id: u16) -> PCWSTR {
    PCWSTR(usize::from(id) as *const u16)
}

fn loword(v: usize) -> u16 {
    (v & 0xFFFF) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn app(action: Action, page: PageId) -> FluentApp {
        let model = WizardModel::new(WizardInit { action, ..Default::default() });
        let root = std::env::temp_dir().join("br-j6-scene");
        FluentApp {
            hwnd: HWND::default(),
            ctx: Ctx::for_test(&root, r"Software\BetterRecallTests\j6-scene"),
            models_outside: std::cell::OnceCell::new(),
            exe: PathBuf::new(),
            allow_downgrade: false,
            licence_text: String::new(),
            catalog: None,
            dev_catalog: None,
            planned: PlannedSelections::default(),
            remaining: None,
            model,
            page_ids: vec![page, page],
            page_index: 1,
            system_check: false,
            first_language: 0,
            lang_open: false,
            lang_hot: 0,
            picked_dark: None,
            gate: Arc::new(CancelGate::new()),
            bytes_done: Arc::new(AtomicU64::new(0)),
            bytes_total: Arc::new(AtomicU64::new(0)),
            download_start: None,
            worker_started: false,
            worker_handle: None,
            finish_message: None,
            exit_code: 0,
            hw_issues: Vec::new(),
            windows_build: 26100,
            installed_version: None,
            incoming_version: None,
            tour: None,
            progress_status: String::new(),
            progress_detail: String::new(),
            progress_pos: 0,
            progress_marquee: false,
            marquee_phase: 0.0,
            marquee_timer_on: false,
            tour_timer_on: false,
            cancel_pending: false,
            dpi: 96,
            text_scale: 1.0,
            palette: fluent::palette(ThemeKind::Light, None, false),
            reduced_motion: true,
            fonts: Some(Fonts::new(1.0, 26100)),
            canvas: None,
            scene: Scene::default(),
            wrapped: None,
            scroll_y: 0,
            wheel_rest: 0,
            drag_thumb: None,
            hover: None,
            pressed: None,
            focus: None,
            show_focus: false,
            tracking_mouse: false,
            access: Access::default(),
        }
    }

    fn scene(app: &mut FluentApp) -> Scene {
        app.build_scene(720, 540, &mut Painter::default())
    }

    #[test]
    fn back_arrow_hidden_where_back_is_dead_and_finish_shown_on_end_pages() {
        let _why = br_testwhy::why!("84fe146 (U34, V28): the wizard left a dead Back button on Progress/Finish and hid Finish; the footer draws no Back there and draws Finish on the end page (J6: now checks the owner-drawn footer)");
        let shown = |page| {
            let s = scene(&mut app(Action::Install, page));
            [ControlId::Back, ControlId::Next, ControlId::Finish]
                .map(|id| s.controls.iter().any(|c| c.id == id))
        };
        assert_eq!([false, false, false], shown(PageId::Progress));
        assert_eq!([false, false, true], shown(PageId::Finish));
        assert_eq!([true, true, false], shown(PageId::Ready));
    }

    #[test]
    fn the_keep_choice_names_a_models_folder_elsewhere() {
        let _why = br_testwhy::why!("r5 uninstaller 3: the first choice said that data and models stay in the data folder although the models were in another folder; it names both folders");
        for elsewhere in [None, Some(PathBuf::from(r"D:\models"))] {
            let mut a = app(Action::Uninstall, PageId::UninstallConfirm);
            a.models_outside = std::cell::OnceCell::from(elsewhere.clone());
            let label = strings::uninstall_keep_label(&a.ctx.home, elsewhere.as_deref());
            assert!(label.contains(&a.ctx.home.display().to_string()));
            assert_eq!(elsewhere.is_some(), label.contains(r"D:\models"));
            let mut painter = Painter::default();
            a.build_scene(720, 540, &mut painter);
            assert!(painter.text_rect(&wide(&label)).is_some(), "{label}");
        }
    }

    #[test]
    fn uninstall_warning_sits_below_all_radios() {
        let _why = br_testwhy::why!("84fe146 (V28): keep-models uninstall warning appeared under wrong radio; warning and confirm checkbox must sit below all 3 radios (J6: now checks the owner-drawn page)");
        for keep_models in [false, true] {
            let mut a = app(Action::Uninstall, PageId::UninstallConfirm);
            a.model.delete_data = true;
            a.model.keep_models = keep_models;
            let warn = wide(if keep_models {
                strings::UNINSTALL_WARNING_KEEP_MODELS
            } else {
                strings::UNINSTALL_WARNING
            });
            let mut painter = Painter::default();
            let s = a.build_scene(720, 540, &mut painter);
            let rect = |id| s.controls.iter().find(|c| c.id == id).expect("control").rect;
            let radios = [ControlId::UninstallKeep, ControlId::UninstallKeepModels, ControlId::UninstallDelete].map(rect);
            let lowest = radios.iter().map(|r| r.y + r.h).fold(0.0, f32::max);
            let text = painter.text_rect(&warn).expect("warning text");
            let check = rect(ControlId::UninstallUnderstand);
            assert!(text.top as f32 > lowest, "warning below the radios");
            assert!(check.y >= text.bottom as f32, "confirm box below the warning");
            assert_eq!(radios[0].x, check.x, "left edge");
        }
    }

    #[test]
    fn small_turns_of_a_fine_wheel_add_up_s26_d8() {
        let _why = br_testwhy::why!("sweep 26 D8: a touchpad or fine wheel sends turns smaller than a whole step, and each one was rounded away, so the licence did not move; what is left of a turn counts for the next one");
        let turned = |turns: &[i32]| {
            let mut a = app(Action::Install, PageId::Licence);
            let r = || RectF::new(0.0, 0.0, 10.0, 10.0);
            a.scene.scroll = Some(ScrollLayout { id: ControlId::Next, viewport: r(), track: r(), thumb: r(), max_scroll: 10_000 });
            for t in turns {
                a.scroll_by_wheel(*t);
            }
            a.scroll_y
        };
        let whole = turned(&[-120]);
        assert!(whole > 0);
        assert_eq!(whole, turned(&[-1; 120]));
        assert_eq!(whole, turned(&[-7, -50, -63]));
        assert_eq!(whole, turned(&[-121, 1]));
    }
}
