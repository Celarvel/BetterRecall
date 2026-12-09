// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Pure wizard state machine: page order, button enabling, defaults, radio mapping, and finish text.
//! Tested directly without creating any Win32 window.

use br_contracts::Edition;
use br_contracts::edition::{InstallChoice, install_choice, preselected_edition};

use crate::cli::Action;
use crate::error::InstallError;
use crate::install::{ModelMode, ModelsResult, Outcome};
use crate::progress::Step;
use crate::strings;
use crate::wizard::ids::{
    IDC_MODELS_FULL, IDC_MODELS_LATER, IDC_MODELS_MINIMAL, IDC_SYSCHECK_FULL, IDC_SYSCHECK_LITE,
    IDD_FINISH, IDD_LICENCE, IDD_MODELS,
    IDD_PROGRESS, IDD_READY, IDD_SYSCHECK, IDD_UNINSTALL_CONFIRM,
};

/// Logical wizard page identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageId {
    Licence,
    SystemCheck,
    Models,
    Ready,
    UninstallConfirm,
    Progress,
    Finish,
}

impl PageId {
    /// Dialog template resource ID corresponding to this page.
    pub fn dialog_id(self) -> u16 {
        match self {
            Self::Licence => IDD_LICENCE,
            Self::SystemCheck => IDD_SYSCHECK,
            Self::Models => IDD_MODELS,
            Self::Ready => IDD_READY,
            Self::UninstallConfirm => IDD_UNINSTALL_CONFIRM,
            Self::Progress => IDD_PROGRESS,
            Self::Finish => IDD_FINISH,
        }
    }

    /// Header title displayed in the Aero Wizard banner for this page.
    pub fn header_title(self, action: Action) -> &'static str {
        match self {
            Self::Licence => strings::LICENCE_HEADER,
            Self::SystemCheck => strings::SYSCHECK_HEADER,
            Self::Models => strings::MODELS_HEADER,
            Self::Ready => strings::READY_HEADER,
            Self::UninstallConfirm => strings::UNINSTALL_HEADER,
            Self::Progress => match action {
                Action::Install => strings::PROGRESS_HEADER_INSTALL,
                Action::Modify => strings::PROGRESS_HEADER_MODIFY,
                Action::Uninstall => strings::PROGRESS_HEADER_UNINSTALL,
            },
            Self::Finish => match action {
                Action::Install => strings::FINISH_HEADER_INSTALL,
                Action::Modify => strings::FINISH_HEADER_MODIFY,
                Action::Uninstall => strings::FINISH_HEADER_UNINSTALL,
            },
        }
    }
}

/// Ordered sequence of pages shown for each installer [`Action`].
pub fn pages_for_action(action: Action) -> &'static [PageId] {
    match action {
        Action::Install => &[
            PageId::Licence,
            PageId::Models,
            PageId::Ready,
            PageId::Progress,
            PageId::Finish,
        ],
        Action::Modify => &[PageId::Models, PageId::Progress, PageId::Finish],
        Action::Uninstall => &[PageId::UninstallConfirm, PageId::Progress, PageId::Finish],
    }
}

/// Plan 0.4.2 item 9: the System check page (edition choice, hardware issues) shows on every
/// fresh install, on an upgrade when stage 1 warns, and whenever the Windows build is refused.
/// Modify and uninstall never show it.
pub fn show_system_check(
    action: Action,
    fresh_install: bool,
    hardware_warns: bool,
    choice: InstallChoice,
) -> bool {
    action == Action::Install
        && (fresh_install || hardware_warns || choice == InstallChoice::Refuse)
}

/// Pages for `action`, with the System check page after the licence when stage 1 of the hardware
/// check found issues (fresh installs and upgrades only).
pub fn pages_for(action: Action, system_check: bool) -> Vec<PageId> {
    let mut pages = pages_for_action(action).to_vec();
    if system_check && action == Action::Install {
        pages.insert(1, PageId::SystemCheck);
    }
    pages
}

/// Button state for the active wizard page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WizardButtons {
    pub back: bool,
    pub next: bool,
    pub finish: bool,
    pub cancel: bool,
    /// Custom label for the Next button (`None` uses the standard `"Next"`).
    pub next_label: Option<&'static str>,
    /// Custom label for the Cancel button (`None` uses the standard `"Cancel"`).
    pub cancel_label: Option<&'static str>,
}

/// Inputs used to initialize [`WizardModel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WizardInit {
    pub action: Action,
    pub existing_model_mode: Option<ModelMode>,
    pub cli_model_mode: Option<ModelMode>,
    pub cli_delete_data: bool,
    /// `/keepmodels` with `/deletedata`.
    pub cli_keep_models: bool,
    pub cli_no_run: bool,
    pub licence_found: bool,
    /// No install marker in the install folder.
    pub fresh_install: bool,
    /// Windows build the floors are judged against (0 = unknown).
    pub windows_build: u32,
    /// Stage 1 of the hardware check warned.
    pub hardware_warns: bool,
    /// Edition installed now (upgrades and Modify keep it).
    pub installed_edition: Edition,
    /// `/edition=` from the command line.
    pub cli_edition: Option<Edition>,
}

impl Default for WizardInit {
    fn default() -> Self {
        Self {
            action: Action::Install,
            existing_model_mode: None,
            cli_model_mode: None,
            cli_delete_data: false,
            cli_keep_models: false,
            cli_no_run: false,
            licence_found: true,
            fresh_install: true,
            windows_build: 0,
            hardware_warns: false,
            installed_edition: Edition::Full,
            cli_edition: None,
        }
    }
}

/// Pure UI state model for the wizard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WizardModel {
    pub action: Action,
    pub licence_found: bool,
    pub licence_accepted: bool,
    pub model_mode: ModelMode,
    pub start_after: bool,
    pub delete_data: bool,
    /// With `delete_data`: the downloaded models stay.
    pub keep_models: bool,
    pub delete_understood: bool,
    pub current_step: Option<Step>,
    pub swap_started: bool,
    pub work_done: bool,
    /// Edition shown on the System check page and used for the model set (plan 0.4.2 item 9).
    pub edition: Edition,
    /// What the Windows build allows.
    pub install_choice: InstallChoice,
    /// Upgrade without `/edition=`: the radios are greyed and the installed edition is kept.
    pub edition_locked: bool,
}

impl WizardModel {
    /// Creates the initial wizard model with defaults for `init.action`.
    pub fn new(init: WizardInit) -> Self {
        let model_mode = match init.action {
            // C6: default the model choice to stored ModelMode on upgrade (fallback to Minimal)
            Action::Install => init
                .cli_model_mode
                .or(init.existing_model_mode)
                .unwrap_or(ModelMode::Minimal),
            Action::Modify => init
                .cli_model_mode
                .or(init.existing_model_mode)
                .unwrap_or(ModelMode::Later),
            Action::Uninstall => ModelMode::Later,
        };
        let install_choice = install_choice(init.windows_build);
        let fresh = init.action == Action::Install && init.fresh_install;
        let edition = match init.cli_edition {
            Some(e) => e,
            None if fresh => preselected_edition(init.windows_build, init.hardware_warns),
            None => init.installed_edition,
        };
        // A Lite-only build never offers Full on a fresh install.
        let edition = if fresh && install_choice != InstallChoice::Both {
            Edition::Lite
        } else {
            edition
        };
        Self {
            edition,
            install_choice,
            edition_locked: !fresh && init.cli_edition.is_none(),
            action: init.action,
            licence_found: init.licence_found,
            licence_accepted: false,
            model_mode,
            start_after: !init.cli_no_run,
            delete_data: init.cli_delete_data,
            keep_models: init.cli_delete_data && init.cli_keep_models,
            delete_understood: false,
            current_step: None,
            swap_started: false,
            work_done: false,
        }
    }

    /// Returns whether Cancel is still permitted during the Progress page.
    /// Cancel is disabled once the file swap starts, and re-enabled during model download
    /// (where it cancels only the download, leaving the app installed).
    pub fn can_cancel(&self) -> bool {
        if self.work_done {
            return false;
        }
        match self.current_step {
            Some(Step::DownloadingModels | Step::CheckingSpeed) => true,
            _ => !self.swap_started,
        }
    }

    /// Updates state when the worker enters `step`.
    pub fn on_step(&mut self, step: Step) {
        self.current_step = Some(step);
        if matches!(
            step,
            Step::Swapping
                | Step::SavingSettings
                | Step::Registering
                | Step::RemovingFiles
                | Step::RemovingModels
                | Step::DeletingData
                | Step::Done
        ) {
            self.swap_started = true;
        }
    }

    /// Computes which wizard buttons should be enabled on `page`.
    pub fn buttons_for(&self, page: PageId) -> WizardButtons {
        match page {
            PageId::Licence => WizardButtons {
                back: false,
                next: self.licence_found && self.licence_accepted,
                finish: false,
                cancel: true,
                next_label: None,
                cancel_label: None,
            },
            PageId::SystemCheck => WizardButtons {
                back: true,
                next: self.install_choice != InstallChoice::Refuse,
                finish: false,
                cancel: true,
                next_label: None,
                cancel_label: None,
            },
            PageId::Models => WizardButtons {
                back: self.action == Action::Install,
                next: true,
                finish: false,
                cancel: true,
                next_label: None,
                cancel_label: None,
            },
            PageId::Ready => WizardButtons {
                back: true,
                next: true,
                finish: false,
                cancel: true,
                next_label: Some(strings::BTN_INSTALL),
                cancel_label: None,
            },
            PageId::UninstallConfirm => WizardButtons {
                back: false,
                next: !self.delete_data || self.delete_understood,
                finish: false,
                cancel: true,
                next_label: Some(strings::BTN_UNINSTALL),
                cancel_label: None,
            },
            PageId::Progress => WizardButtons {
                back: false,
                next: false,
                finish: false,
                cancel: self.can_cancel(),
                next_label: None,
                cancel_label: match self.current_step {
                    _ if self.work_done => None,
                    Some(Step::DownloadingModels) => Some(strings::BTN_STOP_DOWNLOAD),
                    Some(Step::CheckingSpeed) => Some(strings::BTN_SKIP_CHECK),
                    _ => None,
                },
            },
            PageId::Finish => WizardButtons {
                back: false,
                next: false,
                finish: true,
                cancel: false,
                next_label: None,
                cancel_label: None,
            },
        }
    }

    /// `(show, mask)` for `PSM_SHOWWIZBUTTONS`: the Back arrow is shown only where Back works
    /// (sweep 12 V28: a dead arrow was drawn on Installing and Complete), and end pages show
    /// Finish instead of Next. Pure; values are the `PSWIZB_*` flags.
    pub fn show_flags(buttons: &WizardButtons) -> (u32, u32) {
        const BACK: u32 = 0x1;
        const NEXT: u32 = 0x2;
        const FINISH: u32 = 0x4;
        let mut show = if buttons.finish { FINISH } else { NEXT };
        if buttons.back {
            show |= BACK;
        }
        (show, BACK | NEXT | FINISH)
    }

    /// The edition `install()` writes: `None` keeps the installed one (upgrade without `/edition=`).
    pub fn edition_for_install(&self) -> Option<Edition> {
        (!self.edition_locked).then_some(self.edition)
    }

    /// Whether the Full radio can be picked.
    pub fn full_edition_enabled(&self) -> bool {
        !self.edition_locked && self.install_choice == InstallChoice::Both
    }

    /// Whether the Lite radio can be picked.
    pub fn lite_edition_enabled(&self) -> bool {
        !self.edition_locked && self.install_choice != InstallChoice::Refuse
    }

    /// Applies a click on an edition radio; ignored when that radio is greyed.
    pub fn pick_edition(&mut self, control_id: u16) {
        match edition_from_radio(control_id) {
            Some(Edition::Full) if self.full_edition_enabled() => self.edition = Edition::Full,
            Some(Edition::Lite) if self.lite_edition_enabled() => self.edition = Edition::Lite,
            _ => {}
        }
    }

    /// Whether the delete-data warning and "I understand" checkbox are shown on the Uninstall Confirm page.
    pub fn show_delete_warning(&self) -> bool {
        self.delete_data
    }
}

/// Maps a Models page radio button control ID to a [`ModelMode`].
pub fn model_mode_from_radio(control_id: u16) -> Option<ModelMode> {
    match control_id {
        IDC_MODELS_FULL => Some(ModelMode::Full),
        IDC_MODELS_MINIMAL => Some(ModelMode::Minimal),
        IDC_MODELS_LATER => Some(ModelMode::Later),
        _ => None,
    }
}

/// Maps a System check page edition radio to its [`Edition`].
pub fn edition_from_radio(control_id: u16) -> Option<Edition> {
    match control_id {
        IDC_SYSCHECK_FULL => Some(Edition::Full),
        IDC_SYSCHECK_LITE => Some(Edition::Lite),
        _ => None,
    }
}

/// Maps an [`Edition`] to its radio on the System check page.
pub fn radio_from_edition(edition: Edition) -> u16 {
    match edition {
        Edition::Full => IDC_SYSCHECK_FULL,
        Edition::Lite => IDC_SYSCHECK_LITE,
    }
}

/// 0.4.6 S6: the model selection Setup will write, once per edition, so the Models and Ready
/// pages size the edition picked in the wizard (the OCR files differ between Full and Lite), not
/// the installed one.
#[derive(Debug, Default)]
pub struct PlannedSelections {
    pub full: Option<br_fetch::Selection>,
    pub lite: Option<br_fetch::Selection>,
}

impl PlannedSelections {
    /// Builds both plans with `plan(lite)`.
    pub fn build(mut plan: impl FnMut(bool) -> br_fetch::Selection) -> Self {
        Self {
            full: Some(plan(false)),
            lite: Some(plan(true)),
        }
    }

    /// The plan for `edition`.
    pub fn for_edition(&self, edition: Edition) -> Option<&br_fetch::Selection> {
        match edition {
            Edition::Full => self.full.as_ref(),
            Edition::Lite => self.lite.as_ref(),
        }
    }
}

/// Models page in Lite: two radios, "Lite models" (the Full radio) and Later. Picking the
/// download radio keeps a stored Full/Minimal choice (it decides the set after a later switch to
/// Full) and otherwise records Minimal, the fresh-install default.
pub fn lite_model_mode_from_radio(control_id: u16, current: ModelMode) -> Option<ModelMode> {
    match control_id {
        IDC_MODELS_FULL if current == ModelMode::Later => Some(ModelMode::Minimal),
        IDC_MODELS_FULL => Some(current),
        IDC_MODELS_LATER => Some(ModelMode::Later),
        _ => None,
    }
}

/// Radio checked on the Models page for `mode` in `edition` (Lite has no Minimal radio).
pub fn models_radio_for(mode: ModelMode, edition: Edition) -> u16 {
    match (edition, mode) {
        (Edition::Lite, ModelMode::Later) => IDC_MODELS_LATER,
        (Edition::Lite, _) => IDC_MODELS_FULL,
        (Edition::Full, m) => radio_from_model_mode(m),
    }
}

/// Maps a [`ModelMode`] to its radio button control ID on the Models page.
pub fn radio_from_model_mode(mode: ModelMode) -> u16 {
    match mode {
        ModelMode::Full => IDC_MODELS_FULL,
        ModelMode::Minimal => IDC_MODELS_MINIMAL,
        ModelMode::Later => IDC_MODELS_LATER,
    }
}

/// Scales `(done, total)` byte progress to a `0..=1000` progress bar position.
pub fn scale_progress(done: u64, total: u64) -> u32 {
    if total == 0 {
        return 1000;
    }
    let clamped = done.min(total);
    ((clamped as u128 * 1000) / total as u128) as u32
}

/// Text rendered on the Finish page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishMessage {
    pub header: &'static str,
    pub summary: String,
    pub detail: String,
}

/// Formats a successful [`Outcome`] for the Finish page.
pub fn format_finish_outcome(action: Action, outcome: &Outcome) -> FinishMessage {
    let header = PageId::Finish.header_title(action);
    match outcome {
        Outcome::Installed { version, models } => FinishMessage {
            header,
            summary: strings::finish_installed(version),
            detail: format_models_detail(models),
        },
        Outcome::Modified { models, .. } => FinishMessage {
            header,
            summary: strings::FINISH_MODIFIED.to_string(),
            detail: format_models_detail(models),
        },
        Outcome::Uninstalled {
            reboot_required,
            data_folder_kept,
            models_kept,
            data_kept: Some(home),
        } => FinishMessage {
            header,
            summary: if *reboot_required {
                strings::FINISH_UNINSTALLED_REBOOT.to_string()
            } else {
                strings::FINISH_UNINSTALLED.to_string()
            },
            // Sweep 12 V38: a "keep" uninstall says where the data stayed.
            detail: data_folder_kept
                .as_deref()
                .map(strings::finish_uninstalled_data_kept)
                .into_iter()
                .chain(Some(strings::finish_uninstalled_kept_all(
                    home,
                    models_kept.as_deref(),
                )))
                .collect::<Vec<_>>()
                .join(" "),
        },
        Outcome::Uninstalled {
            reboot_required,
            data_folder_kept,
            models_kept,
            data_kept: None,
        } => FinishMessage {
            header,
            summary: if *reboot_required {
                strings::FINISH_UNINSTALLED_REBOOT.to_string()
            } else {
                strings::FINISH_UNINSTALLED.to_string()
            },
            // N2: tell the user when delete-data kept the folder due to unknown files
            detail: [
                data_folder_kept
                    .as_deref()
                    .map(strings::finish_uninstalled_data_kept),
                models_kept
                    .as_deref()
                    .map(strings::finish_uninstalled_models_kept),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" "),
        },
        Outcome::NothingToDo => FinishMessage {
            header,
            summary: strings::FINISH_NOTHING_TO_DO.to_string(),
            detail: String::new(),
        },
        Outcome::Relaunched => FinishMessage {
            header,
            summary: String::new(),
            detail: String::new(),
        },
    }
}

fn format_models_detail(models: &ModelsResult) -> String {
    match models {
        ModelsResult::Complete | ModelsResult::Skipped => String::new(),
        ModelsResult::Offline => strings::FINISH_MODELS_OFFLINE.to_string(),
        ModelsResult::Cancelled => strings::FINISH_MODELS_CANCELLED.to_string(),
        ModelsResult::Failed(reason) => strings::finish_models_failed(reason),
    }
}

/// Formats an [`InstallError`] with actionable hints for common failures.
pub fn format_finish_error(err: &InstallError) -> FinishMessage {
    match err {
        InstallError::Cancelled => FinishMessage {
            header: strings::FINISH_HEADER_CANCELLED,
            summary: strings::FINISH_CANCELLED.to_string(),
            detail: String::new(),
        },
        InstallError::InUse { .. } => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: err.to_string(),
            detail: strings::HINT_IN_USE.to_string(),
        },
        InstallError::NotEnoughSpace { needed, available } => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: err.to_string(),
            detail: strings::hint_not_enough_space(*needed, *available),
        },
        InstallError::Downgrade {
            installed,
            incoming,
        } => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: err.to_string(),
            detail: strings::hint_downgrade(installed, incoming),
        },
        InstallError::AlreadyRunning => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: err.to_string(),
            detail: strings::HINT_ALREADY_RUNNING.to_string(),
        },
        InstallError::Payload(_) => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: err.to_string(),
            detail: strings::HINT_PAYLOAD.to_string(),
        },
        InstallError::Models(_) => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: err.to_string(),
            detail: strings::HINT_MODELS.to_string(),
        },
        InstallError::Integrity(_) => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: err.to_string(),
            detail: strings::HINT_INTEGRITY.to_string(),
        },
        InstallError::Other(_)
        | InstallError::Usage(_)
        | InstallError::UnsupportedWindows(_)
        | InstallError::Io { .. } => {
            FinishMessage {
                header: strings::FINISH_HEADER_ERROR,
                summary: err.to_string(),
                detail: String::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    // Sweep 12 V28 + sweep 11 U34: no dead Back arrow on Installing / Complete; end pages show
    // Finish (not Next); pages where Back works keep it.
    #[test]
    fn back_arrow_hidden_where_back_is_dead_and_finish_shown_on_end_pages() {
        let m = WizardModel::new(WizardInit::default());
        let mask = 0x1 | 0x2 | 0x4;
        assert_eq!(
            (0x2, mask),
            WizardModel::show_flags(&m.buttons_for(PageId::Progress))
        );
        assert_eq!(
            (0x4, mask),
            WizardModel::show_flags(&m.buttons_for(PageId::Finish))
        );
        assert_eq!(
            (0x2 | 0x1, mask),
            WizardModel::show_flags(&m.buttons_for(PageId::Ready))
        );
    }

    // Sweep 12 V38: the delete warning and "I understand" sit below all three radios at the
    // radios' left edge, not indented under the last one.
    #[test]
    fn uninstall_warning_sits_below_all_radios() {
        let rc = include_str!("../../build.rs");
        let control = |id: &str| -> (i32, i32, i32) {
            let line = rc
                .lines()
                .find(|l| l.contains(&format!("\"\", {id},")))
                .unwrap_or_else(|| panic!("control {id}"));
            let nums: Vec<i32> = line
                .split(',')
                .skip(2)
                .take(4)
                .map(|v| v.trim().parse().unwrap())
                .collect();
            (nums[0], nums[1], nums[1] + nums[3])
        };
        let radios = ["1301", "1305", "1302"].map(control);
        let lowest = radios.iter().map(|r| r.2).max().unwrap();
        for id in ["1303", "1304"] {
            let (x, y, _) = control(id);
            assert_eq!(radios[0].0, x, "{id} left edge");
            assert!(y > lowest, "{id} below the radios");
        }
    }

    #[test]
    fn page_order_matches_action() {
        assert_eq!(
            pages_for_action(Action::Install),
            &[
                PageId::Licence,
                PageId::Models,
                PageId::Ready,
                PageId::Progress,
                PageId::Finish
            ]
        );
        assert_eq!(
            pages_for_action(Action::Modify),
            &[PageId::Models, PageId::Progress, PageId::Finish]
        );
        assert_eq!(
            pages_for_action(Action::Uninstall),
            &[PageId::UninstallConfirm, PageId::Progress, PageId::Finish]
        );
    }

    #[test]
    fn system_check_page_only_on_install_with_issues() {
        assert_eq!(
            pages_for(Action::Install, true),
            vec![
                PageId::Licence,
                PageId::SystemCheck,
                PageId::Models,
                PageId::Ready,
                PageId::Progress,
                PageId::Finish
            ]
        );
        assert_eq!(pages_for(Action::Install, false), pages_for_action(Action::Install));
        assert_eq!(pages_for(Action::Modify, true), pages_for_action(Action::Modify));
        assert_eq!(pages_for(Action::Uninstall, true), pages_for_action(Action::Uninstall));
        let b = WizardModel::new(WizardInit::default()).buttons_for(PageId::SystemCheck);
        assert!(b.back && b.next && b.cancel && !b.finish);
        assert_eq!(PageId::SystemCheck.dialog_id(), IDD_SYSCHECK);
        let lines = strings::hw_issue_lines(&[
            crate::hwcheck::HwIssue::FewCores(4),
            crate::hwcheck::HwIssue::LowRam(8 * 1024),
        ]);
        assert_eq!(
            lines,
            "\u{2022} 4 CPU cores. 6 or more are recommended.\r\n\u{2022} 8 GB of memory. 12 GB or more are recommended."
        );
    }

    #[test]
    fn default_selections_match_spec() {
        let install = WizardModel::new(WizardInit::default());
        assert_eq!(install.model_mode, ModelMode::Minimal);
        assert!(install.start_after);
        assert!(!install.licence_accepted);

        let install_norun = WizardModel::new(WizardInit {
            cli_no_run: true,
            ..Default::default()
        });
        assert!(!install_norun.start_after);

        let modify = WizardModel::new(WizardInit {
            action: Action::Modify,
            existing_model_mode: Some(ModelMode::Full),
            ..Default::default()
        });
        assert_eq!(modify.model_mode, ModelMode::Full);

        let uninstall = WizardModel::new(WizardInit {
            action: Action::Uninstall,
            ..Default::default()
        });
        assert!(!uninstall.delete_data);
        assert!(!uninstall.delete_understood);
    }

    #[test]
    fn licence_page_button_enabling() {
        let mut m = WizardModel::new(WizardInit {
            licence_found: true,
            ..Default::default()
        });
        assert!(!m.buttons_for(PageId::Licence).next);
        assert!(!m.buttons_for(PageId::Licence).back);
        assert!(m.buttons_for(PageId::Licence).cancel);

        m.licence_accepted = true;
        assert!(m.buttons_for(PageId::Licence).next);

        // Missing licence keeps Next disabled even if accepted is toggled.
        let mut missing = WizardModel::new(WizardInit {
            licence_found: false,
            ..Default::default()
        });
        missing.licence_accepted = true;
        assert!(!missing.buttons_for(PageId::Licence).next);
    }

    #[test]
    fn models_and_ready_buttons() {
        let install = WizardModel::new(WizardInit::default());
        let mb = install.buttons_for(PageId::Models);
        assert!(mb.back);
        assert!(mb.next);

        let rb = install.buttons_for(PageId::Ready);
        assert!(rb.back);
        assert!(rb.next);
        assert_eq!(rb.next_label, Some(strings::BTN_INSTALL));

        let modify = WizardModel::new(WizardInit {
            action: Action::Modify,
            ..Default::default()
        });
        assert!(!modify.buttons_for(PageId::Models).back);
        assert!(modify.buttons_for(PageId::Models).next);
    }

    #[test]
    fn uninstall_confirm_requires_understanding_when_deleting_data() {
        let mut m = WizardModel::new(WizardInit {
            action: Action::Uninstall,
            ..Default::default()
        });
        // Keep data (default): Next ("Uninstall") enabled immediately, warning hidden.
        assert!(!m.show_delete_warning());
        let b = m.buttons_for(PageId::UninstallConfirm);
        assert!(b.next);
        assert_eq!(b.next_label, Some(strings::BTN_UNINSTALL));

        // Delete data without "I understand": Next disabled, warning shown.
        m.delete_data = true;
        assert!(m.show_delete_warning());
        assert!(!m.buttons_for(PageId::UninstallConfirm).next);

        // Delete data with "I understand": Next enabled.
        m.delete_understood = true;
        assert!(m.buttons_for(PageId::UninstallConfirm).next);
    }

    #[test]
    fn progress_cancel_allowed_until_swap_and_finish_only_finish() {
        let mut m = WizardModel::new(WizardInit::default());
        m.on_step(Step::Verifying);
        assert!(m.can_cancel());
        assert!(m.buttons_for(PageId::Progress).cancel);
        assert!(!m.buttons_for(PageId::Progress).back);

        m.on_step(Step::Extracting);
        assert!(m.can_cancel());

        m.on_step(Step::Closing);
        assert!(m.can_cancel());

        m.on_step(Step::Swapping);
        assert!(!m.can_cancel());
        assert!(!m.buttons_for(PageId::Progress).cancel);

        // Cancel is re-enabled during model download (cancels only the download).
        m.on_step(Step::DownloadingModels);
        assert!(m.can_cancel());
        assert!(m.buttons_for(PageId::Progress).cancel);
        assert_eq!(
            m.buttons_for(PageId::Progress).cancel_label,
            Some(strings::BTN_STOP_DOWNLOAD)
        );

        // Sweep 9 C2: the stage 2 speed check can be skipped.
        m.on_step(Step::CheckingSpeed);
        assert!(m.can_cancel());
        assert_eq!(
            m.buttons_for(PageId::Progress).cancel_label,
            Some(strings::BTN_SKIP_CHECK)
        );

        m.on_step(Step::Done);
        assert!(!m.can_cancel());

        let fb = m.buttons_for(PageId::Finish);
        assert!(fb.finish);
        assert!(!fb.back);
        assert!(!fb.next);
        assert!(!fb.cancel);
    }

    #[test]
    fn radio_button_mapping_round_trips() {
        for mode in [ModelMode::Full, ModelMode::Minimal, ModelMode::Later] {
            let id = radio_from_model_mode(mode);
            assert_eq!(model_mode_from_radio(id), Some(mode));
        }
        assert_eq!(model_mode_from_radio(9999), None);
    }

    #[test]
    fn finish_messages_cover_success_cancel_and_common_errors() {
        let ok = format_finish_outcome(
            Action::Install,
            &Outcome::Installed {
                version: "0.3.0-dev".to_string(),
                models: ModelsResult::Complete,
            },
        );
        assert_eq!(ok.summary, "BetterRecall 0.3.0-dev is installed.");
        assert!(ok.detail.is_empty());

        let offline = format_finish_outcome(
            Action::Install,
            &Outcome::Installed {
                version: "0.3.0-dev".to_string(),
                models: ModelsResult::Offline,
            },
        );
        assert_eq!(offline.detail, strings::FINISH_MODELS_OFFLINE);

        let dl_cancelled = format_finish_outcome(
            Action::Install,
            &Outcome::Installed {
                version: "0.3.0-dev".to_string(),
                models: ModelsResult::Cancelled,
            },
        );
        assert_eq!(dl_cancelled.detail, strings::FINISH_MODELS_CANCELLED);

        let dl_failed = format_finish_outcome(
            Action::Install,
            &Outcome::Installed {
                version: "0.3.0-dev".to_string(),
                models: ModelsResult::Failed("hash mismatch".to_string()),
            },
        );
        assert!(dl_failed.detail.contains("hash mismatch"));

        // N10: the URL shrinks to its host and the repeated cause is shown once.
        let long = "transfer failed for https://huggingface.co/x/y/resolve/abc/model.onnx: io: No such host is known. (os error 11001): io: No such host is known. (os error 11001)";
        assert_eq!(
            "transfer failed for huggingface.co: io: No such host is known. (os error 11001)",
            strings::short_failure_reason(long)
        );
        assert_eq!("hash mismatch", strings::short_failure_reason("hash mismatch"));

        let cancelled = format_finish_error(&InstallError::Cancelled);
        assert_eq!(cancelled.header, strings::FINISH_HEADER_CANCELLED);
        assert!(cancelled.summary.contains("Nothing was changed"));

        let in_use = format_finish_error(&InstallError::InUse {
            path: PathBuf::from(r"C:\install"),
        });
        assert_eq!(in_use.detail, strings::HINT_IN_USE);

        let space = format_finish_error(&InstallError::NotEnoughSpace {
            needed: 2 * 1_073_741_824,
            available: 1_073_741_824,
        });
        assert!(space.detail.contains("2.00 GB"));
        assert!(space.detail.contains("1.00 GB"));

        let downgrade = format_finish_error(&InstallError::Downgrade {
            installed: "0.3.1".to_string(),
            incoming: "0.3.0".to_string(),
        });
        assert!(downgrade.detail.contains("0.3.1"));
        assert!(downgrade.detail.contains("0.3.0"));
    }

    #[test]
    fn scale_progress_bounds() {
        assert_eq!(scale_progress(0, 1000), 0);
        assert_eq!(scale_progress(500, 1000), 500);
        assert_eq!(scale_progress(1000, 1000), 1000);
        assert_eq!(scale_progress(1500, 1000), 1000);
        assert_eq!(scale_progress(0, 0), 1000);
    }

    #[test]
    fn catalog_sizes_and_download_progress_formatting() {
        use std::time::Duration;

        let cat = br_fetch::Catalog::embedded().expect("embedded catalog");
        assert_eq!(
            strings::model_mode_radio_label(ModelMode::Full, Some(&cat), None),
            "Full (about 5.1 GB)"
        );
        assert_eq!(
            strings::model_mode_radio_label(ModelMode::Minimal, Some(&cat), None),
            "Minimal (about 2.0 GB)"
        );
        assert_eq!(
            strings::model_mode_radio_label(ModelMode::Later, Some(&cat), None),
            "Install models later"
        );
        // Sweep 13 N11: with the selection Setup writes on an Intel PC without an NPU (OpenVINO
        // graphs only, no SigLIP 2) Full counts what this PC downloads, about 3.1 GB.
        let intel = br_fetch::HardwareProfile {
            intel_cpu: true,
            ..Default::default()
        };
        let mut planned = br_fetch::Selection::default();
        crate::install::apply_hardware_selection(&mut planned, &intel, false, false);
        // 0.4.5-beta.part2: no settings yet, full edition, CPU only: BetterRecall OCR int8; the
        // other recogniser files are not downloaded, nor the original on a fresh install (sweep 14 B4).
        let none = std::path::Path::new("K:/__br_no_such_dir__");
        crate::install::apply_ocr_selection(&mut planned, none, none, &intel, false);
        let ocr_out = planned.exclude_files.get("ocr").cloned().unwrap_or_default();
        assert!(ocr_out.contains("rec-br.onnx") && ocr_out.contains("rec-br-lite.int8.onnx"));
        assert!(!ocr_out.contains("rec-br.int8.onnx") && ocr_out.contains("rec-main.onnx"));
        let full = crate::install::set_download_bytes(&cat, br_fetch::ModelSet::Full, Some(&planned));
        assert!(
            (2_500_000_000..3_600_000_000).contains(&full),
            "Full on an Intel PC: {full}"
        );
        assert!(
            strings::model_mode_radio_label(ModelMode::Full, Some(&cat), Some(&planned))
                .starts_with("Full (about 2.")
        );

        let prog = strings::format_download_progress(
            50_000_000,
            200_000_000,
            Duration::from_secs(2),
        );
        assert!(prog.contains("50.0 MB / 200.0 MB"));
        assert!(prog.contains("25.0 MB/s"));

        // C2: removal notice lists component IDs and size.
        let notice = strings::modify_removal_notice(
            &["whisper-large-v3-turbo", "siglip2-base"],
            2_900_000_000,
        );
        assert!(notice.contains("whisper-large-v3-turbo"));
        assert!(notice.contains("siglip2-base"));
        assert!(notice.contains("2.9 GB"));

        // F4: RemovingModels disables Cancel on Progress page.
        let mut m = WizardModel::new(WizardInit {
            action: Action::Modify,
            ..Default::default()
        });
        m.on_step(Step::DownloadingModels);
        assert!(m.can_cancel());
        m.on_step(Step::RemovingModels);
        assert!(!m.can_cancel());

        // N2: Uninstalled with data_folder_kept names the folder in detail.
        let kept = format_finish_outcome(
            Action::Uninstall,
            &Outcome::Uninstalled {
                reboot_required: false,
                data_folder_kept: Some(PathBuf::from(r"C:\dev\home")),
                models_kept: None,
                data_kept: None,
            },
        );
        assert!(kept.detail.contains(r"C:\dev\home"));
        // Kept models are named on the Finish page.
        let models = format_finish_outcome(
            Action::Uninstall,
            &Outcome::Uninstalled {
                reboot_required: false,
                data_folder_kept: None,
                models_kept: Some(PathBuf::from(r"C:\dev\home\models")),
                data_kept: None,
            },
        );
        assert!(models.detail.contains(r"C:\dev\home\models"));
        assert!(!models.detail.contains("were not created"));
        // Sweep 12 V38: "Keep my data and models" names the folder that stayed.
        let keep = format_finish_outcome(
            Action::Uninstall,
            &Outcome::Uninstalled {
                reboot_required: false,
                data_folder_kept: None,
                models_kept: None,
                data_kept: Some(PathBuf::from(r"C:\dev\home")),
            },
        );
        assert_eq!(
            r"Your data and models are still in C:\dev\home.",
            keep.detail
        );
        let keep_custom = format_finish_outcome(
            Action::Uninstall,
            &Outcome::Uninstalled {
                reboot_required: false,
                data_folder_kept: None,
                models_kept: Some(PathBuf::from(r"D:\models")),
                data_kept: Some(PathBuf::from(r"C:\dev\home")),
            },
        );
        assert_eq!(
            r"Your data is still in C:\dev\home and your models in D:\models.",
            keep_custom.detail
        );
    }

    /// 0.4.6 S6: the Ready page shows the same size as the Models page for the same plan.
    #[test]
    fn ready_summary_matches_models_label_for_same_plan() {
        let cat = br_fetch::Catalog::embedded().expect("embedded catalog");
        let none = std::path::Path::new("K:/__br_no_such_dir__");
        let intel = br_fetch::HardwareProfile {
            intel_cpu: true,
            ..Default::default()
        };
        // The size text inside the parentheses.
        let size = |s: &str| -> String {
            let open = s.find('(').expect("size in label");
            let close = s.rfind(')').expect("size in label");
            s[open + 1..close].to_string()
        };
        for profile in [&intel, &br_fetch::HardwareProfile::default()] {
            let plans = PlannedSelections::build(|lite| {
                crate::install::planned_selection(none, profile, none, lite, Some(&cat))
            });
            let full_plan = plans.for_edition(Edition::Full);
            for mode in [ModelMode::Full, ModelMode::Minimal] {
                let label = strings::model_mode_radio_label(mode, Some(&cat), full_plan);
                let ready = strings::ready_models_summary(mode, Some(&cat), full_plan);
                assert_eq!(size(&label), size(&ready), "{mode:?}: {label} vs {ready}");
            }
            let lite_plan = plans.for_edition(Edition::Lite);
            let label = strings::lite_models_radio_label(Some(&cat), lite_plan);
            let ready = strings::ready_lite_models_summary(ModelMode::Minimal, Some(&cat), lite_plan);
            assert_eq!(size(&label), size(&ready), "Lite: {label} vs {ready}");
        }
        // Full on an Intel PC downloads less than the catalog total, and Ready says so too.
        let plans = PlannedSelections::build(|lite| {
            crate::install::planned_selection(none, &intel, none, lite, Some(&cat))
        });
        assert_ne!(
            strings::ready_models_summary(ModelMode::Full, Some(&cat), None),
            strings::ready_models_summary(ModelMode::Full, Some(&cat), plans.for_edition(Edition::Full))
        );
    }

    /// 0.4.6 S6: an upgrade of a Full install switched to Lite sizes the Lite OCR files.
    #[test]
    fn planned_follows_chosen_edition() {
        let cat = br_fetch::Catalog::embedded().expect("embedded catalog");
        let none = std::path::Path::new("K:/__br_no_such_dir__");
        let cpu = br_fetch::HardwareProfile::default();
        let plans = PlannedSelections::build(|lite| {
            crate::install::planned_selection(none, &cpu, none, lite, Some(&cat))
        });
        let m = WizardModel::new(WizardInit {
            action: Action::Install,
            fresh_install: false,
            windows_build: 26100,
            installed_edition: Edition::Full,
            cli_edition: Some(Edition::Lite),
            ..Default::default()
        });
        assert_eq!(Edition::Lite, m.edition);
        let ex = |sel: Option<&br_fetch::Selection>| {
            sel.and_then(|s| s.exclude_files.get("ocr").cloned())
                .unwrap_or_default()
        };
        let chosen = ex(plans.for_edition(m.edition));
        assert!(!chosen.contains("rec-br-lite.int8.onnx"), "{chosen:?}");
        assert!(chosen.contains("rec-br.int8.onnx"), "{chosen:?}");
        let installed = ex(plans.for_edition(Edition::Full));
        assert!(installed.contains("rec-br-lite.int8.onnx"), "{installed:?}");
        assert!(!installed.contains("rec-br.int8.onnx"), "{installed:?}");
    }

    #[test]
    fn planned_ocr_selection_fresh_install_profiles_and_editions() {
        use std::collections::BTreeSet;

        let cat = br_fetch::Catalog::embedded().expect("embedded catalog");
        let none = std::path::Path::new("K:/__br_no_such_dir__");
        let set = |items: &[&str]| -> BTreeSet<String> {
            items.iter().map(|s| (*s).to_string()).collect()
        };

        // (a) Fresh install, no settings, Intel iGPU only (like HD 630, no NPU), Full edition:
        // keeps rec-br.onnx + dict-vi.txt, excludes all other variants and the original.
        let igpu = br_fetch::HardwareProfile {
            intel_cpu: true,
            intel_gpu: true,
            ..Default::default()
        };
        assert_eq!(
            vec!["rec-br.onnx", "dict-vi.txt"],
            br_contracts::ocr_models::wanted_files("auto", "auto", "auto", false, false, true)
        );
        let planned_igpu = crate::install::planned_selection(none, &igpu, none, false, Some(&cat));
        let ex_igpu = planned_igpu.exclude_files.get("ocr").cloned().unwrap_or_default();
        assert_eq!(
            ex_igpu,
            set(&[
                "rec-br.fp16.onnx",
                "rec-br.int8.onnx",
                "rec-br-lite.onnx",
                "rec-br-lite.fp16.onnx",
                "rec-br-lite.int8.onnx",
                "rec-main.onnx",
                "dict-main.txt",
            ])
        );
        assert!(!ex_igpu.contains("rec-br.onnx") && !ex_igpu.contains("dict-vi.txt"));

        // (b) Fresh install, no settings, CPU only, Full edition:
        // keeps rec-br.int8.onnx + dict-vi.txt, excludes all other variants and the original.
        let cpu = br_fetch::HardwareProfile::default();
        assert_eq!(
            vec!["rec-br.int8.onnx", "dict-vi.txt"],
            br_contracts::ocr_models::wanted_files("auto", "auto", "auto", false, false, false)
        );
        let planned_cpu = crate::install::planned_selection(none, &cpu, none, false, Some(&cat));
        let ex_cpu = planned_cpu.exclude_files.get("ocr").cloned().unwrap_or_default();
        assert_eq!(
            ex_cpu,
            set(&[
                "rec-br.onnx",
                "rec-br.fp16.onnx",
                "rec-br-lite.onnx",
                "rec-br-lite.fp16.onnx",
                "rec-br-lite.int8.onnx",
                "rec-main.onnx",
                "dict-main.txt",
            ])
        );
        assert!(!ex_cpu.contains("rec-br.int8.onnx") && !ex_cpu.contains("dict-vi.txt"));

        // Lite edition (both iGPU and CPU only): keeps rec-br-lite.int8.onnx + dict-vi.txt.
        for profile in [&igpu, &cpu] {
            assert_eq!(
                vec!["rec-br-lite.int8.onnx", "dict-vi.txt"],
                br_contracts::ocr_models::wanted_files(
                    "auto",
                    "auto",
                    "auto",
                    true,
                    profile.intel_npu,
                    profile.intel_gpu,
                )
            );
            let planned_lite =
                crate::install::planned_selection(none, profile, none, true, Some(&cat));
            let ex_lite = planned_lite.exclude_files.get("ocr").cloned().unwrap_or_default();
            assert_eq!(
                ex_lite,
                set(&[
                    "rec-br.onnx",
                    "rec-br.fp16.onnx",
                    "rec-br.int8.onnx",
                    "rec-br-lite.onnx",
                    "rec-br-lite.fp16.onnx",
                    "rec-main.onnx",
                    "dict-main.txt",
                ])
            );
            assert!(!ex_lite.contains("rec-br-lite.int8.onnx") && !ex_lite.contains("dict-vi.txt"));
        }
    }

    #[test]
    fn edition_preselection_and_system_check_page() {
        use br_contracts::Edition;
        use br_contracts::edition::InstallChoice;

        // Fresh install on Windows 11: Full unless the hardware check warns.
        let strong = WizardModel::new(WizardInit {
            windows_build: 26100,
            ..Default::default()
        });
        assert_eq!(Edition::Full, strong.edition);
        assert_eq!(Some(Edition::Full), strong.edition_for_install());
        assert!(strong.full_edition_enabled() && strong.lite_edition_enabled());
        let weak = WizardModel::new(WizardInit {
            windows_build: 26100,
            hardware_warns: true,
            ..Default::default()
        });
        assert_eq!(Edition::Lite, weak.edition);
        assert!(weak.full_edition_enabled(), "a weak PC may still pick Full");

        // Windows 10: Lite only, Full greyed; a click on Full changes nothing.
        let mut win10 = WizardModel::new(WizardInit {
            windows_build: 19045,
            ..Default::default()
        });
        assert_eq!(InstallChoice::LiteOnly, win10.install_choice);
        assert_eq!(Edition::Lite, win10.edition);
        assert!(!win10.full_edition_enabled());
        win10.pick_edition(IDC_SYSCHECK_FULL);
        assert_eq!(Edition::Lite, win10.edition);
        assert!(win10.buttons_for(PageId::SystemCheck).next);

        // Below the Lite floor: Next disabled.
        let old = WizardModel::new(WizardInit {
            windows_build: 18363,
            ..Default::default()
        });
        assert!(!old.buttons_for(PageId::SystemCheck).next);
        assert!(!old.lite_edition_enabled());

        // Picking works both ways on a capable build.
        let mut m = WizardModel::new(WizardInit {
            windows_build: 22631,
            ..Default::default()
        });
        m.pick_edition(radio_from_edition(Edition::Lite));
        assert_eq!(Some(Edition::Lite), m.edition_for_install());
        m.pick_edition(IDC_SYSCHECK_FULL);
        assert_eq!(Edition::Full, m.edition);

        // Upgrade keeps the installed edition, greyed; /edition= unlocks it.
        let mut up = WizardModel::new(WizardInit {
            fresh_install: false,
            windows_build: 26100,
            hardware_warns: true,
            installed_edition: Edition::Full,
            ..Default::default()
        });
        assert_eq!(Edition::Full, up.edition);
        assert_eq!(None, up.edition_for_install());
        up.pick_edition(IDC_SYSCHECK_LITE);
        assert_eq!(Edition::Full, up.edition);
        let up_cli = WizardModel::new(WizardInit {
            fresh_install: false,
            installed_edition: Edition::Full,
            cli_edition: Some(Edition::Lite),
            ..Default::default()
        });
        assert_eq!(Some(Edition::Lite), up_cli.edition_for_install());
        let modify = WizardModel::new(WizardInit {
            action: Action::Modify,
            installed_edition: Edition::Lite,
            ..Default::default()
        });
        assert_eq!(Edition::Lite, modify.edition);
        assert_eq!(None, modify.edition_for_install());

        // Page shown: every fresh install, an upgrade only when warned or refused.
        assert!(show_system_check(Action::Install, true, false, InstallChoice::Both));
        assert!(!show_system_check(Action::Install, false, false, InstallChoice::Both));
        assert!(show_system_check(Action::Install, false, true, InstallChoice::Both));
        assert!(show_system_check(Action::Install, false, false, InstallChoice::Refuse));
        assert!(!show_system_check(Action::Modify, true, true, InstallChoice::Refuse));
        assert!(!show_system_check(Action::Uninstall, true, true, InstallChoice::Both));
    }

    #[test]
    fn lite_models_page_radios() {
        use br_contracts::Edition;

        assert_eq!(
            Some(ModelMode::Minimal),
            lite_model_mode_from_radio(IDC_MODELS_FULL, ModelMode::Later)
        );
        assert_eq!(
            Some(ModelMode::Full),
            lite_model_mode_from_radio(IDC_MODELS_FULL, ModelMode::Full)
        );
        assert_eq!(
            Some(ModelMode::Later),
            lite_model_mode_from_radio(IDC_MODELS_LATER, ModelMode::Full)
        );
        assert_eq!(None, lite_model_mode_from_radio(IDC_MODELS_MINIMAL, ModelMode::Full));
        assert_eq!(IDC_MODELS_FULL, models_radio_for(ModelMode::Minimal, Edition::Lite));
        assert_eq!(IDC_MODELS_LATER, models_radio_for(ModelMode::Later, Edition::Lite));
        assert_eq!(IDC_MODELS_MINIMAL, models_radio_for(ModelMode::Minimal, Edition::Full));

        let cat = br_fetch::Catalog::embedded().expect("embedded catalog");
        assert!(strings::lite_models_radio_label(Some(&cat), None).starts_with("Lite models (about "));
        assert!(
            strings::ready_lite_models_summary(ModelMode::Minimal, Some(&cat), None)
                .starts_with("Models to download: Lite (about ")
        );
        assert_eq!(
            strings::ready_models_summary(ModelMode::Later, None, None),
            strings::ready_lite_models_summary(ModelMode::Later, None, None)
        );
        assert_eq!(
            "BetterRecall Lite 0.4.2 is installed.",
            strings::finish_installed_as(Edition::Lite.product_name(), "0.4.2")
        );
    }

    #[test]
    fn ner_selection_follows_device_setting() {
        let none = std::path::Path::new("K:/__br_no_such_dir__");
        let cat = br_fetch::Catalog {
            repo: "Celarvel/BetterRecall-models".to_string(),
            revision: "0".repeat(40),
            base_url: "https://huggingface.co/Celarvel/BetterRecall-models/resolve/test".to_string(),
            components: vec![br_fetch::Component {
                id: "ner".to_string(),
                sets: vec!["full".to_string(), "minimal".to_string()],
                bytes: 20,
                files: vec![
                    br_fetch::CatalogFile {
                        path: "model.onnx".to_string(),
                        size: 12,
                        sha256: "a".repeat(64),
                        backend: None,
                    },
                    br_fetch::CatalogFile {
                        path: "model.int8.onnx".to_string(),
                        size: 8,
                        sha256: "b".repeat(64),
                        backend: None,
                    },
                ],
            }],
        };

        // Fresh install without settings: CPU -> keeps model.int8.onnx, excludes model.onnx.
        let mut sel = br_fetch::Selection::default();
        crate::install::apply_ner_selection(&mut sel, none, none, Some(&cat));
        let ner_out = sel.exclude_files.get("ner").cloned().unwrap_or_default();
        assert!(ner_out.contains("model.onnx"));
        assert!(!ner_out.contains("model.int8.onnx"));

        // With kept settings selecting iGPU: keeps model.onnx, excludes model.int8.onnx.
        let tmp = std::env::temp_dir().join(format!("br-inst-ner-sel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(
            br_contracts::DataPaths::settings_file(&tmp),
            r#"{"ocr":{"device":"igpu"},"inference":{"device":"auto"}}"#,
        )
        .unwrap();
        let mut sel_gpu = br_fetch::Selection::default();
        crate::install::apply_ner_selection(&mut sel_gpu, none, &tmp, Some(&cat));
        let gpu_out = sel_gpu.exclude_files.get("ner").cloned().unwrap_or_default();
        assert!(gpu_out.contains("model.int8.onnx"));
        assert!(!gpu_out.contains("model.onnx"));

        // If inference.device pins CPU, NER stays on CPU even with ocr.device = igpu.
        std::fs::write(
            br_contracts::DataPaths::settings_file(&tmp),
            r#"{"ocr":{"device":"igpu"},"inference":{"device":"cpu"}}"#,
        )
        .unwrap();
        let mut sel_cpu = br_fetch::Selection::default();
        crate::install::apply_ner_selection(&mut sel_cpu, none, &tmp, Some(&cat));
        let cpu_out = sel_cpu.exclude_files.get("ner").cloned().unwrap_or_default();
        assert!(cpu_out.contains("model.onnx"));
        assert!(!cpu_out.contains("model.int8.onnx"));

        // Upgrade with old-size stock model.onnx on disk + CPU: keep ONLY model.int8.onnx.
        let models = tmp.join("models");
        std::fs::create_dir_all(models.join("ner")).unwrap();
        std::fs::write(models.join("ner").join("model.onnx"), b"old-stock-wrong-size").unwrap();
        let mut sel_old = br_fetch::Selection::default();
        crate::install::apply_ner_selection(&mut sel_old, &models, &tmp, Some(&cat));
        let old_out = sel_old.exclude_files.get("ner").cloned().unwrap_or_default();
        assert!(old_out.contains("model.onnx"));
        assert!(!old_out.contains("model.int8.onnx"));

        // Current catalog-size model.onnx on disk + CPU (wanted int8 missing): keep both.
        std::fs::write(models.join("ner").join("model.onnx"), b"exact12bytes").unwrap();
        let mut sel_cur = br_fetch::Selection::default();
        crate::install::apply_ner_selection(&mut sel_cur, &models, &tmp, Some(&cat));
        let cur_out = sel_cur.exclude_files.get("ner").cloned().unwrap_or_default();
        assert!(!cur_out.contains("model.onnx"));
        assert!(!cur_out.contains("model.int8.onnx"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
