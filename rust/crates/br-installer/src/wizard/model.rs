// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Pure wizard state machine: page order, button enabling, defaults, radio mapping, and finish text.

use br_contracts::Edition;
use br_contracts::edition::{InstallChoice, install_choice, preselected_edition};

use crate::cli::Action;
use crate::error::InstallError;
use crate::install::{ModelMode, ModelsResult, Outcome};
use crate::progress::Step;
use crate::strings;
use crate::wizard::ids::{
    IDC_MODELS_FULL, IDC_MODELS_LATER, IDC_MODELS_MINIMAL, IDC_SYSCHECK_FULL, IDC_SYSCHECK_LITE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageId {
    Language,
    Choose,
    Licence,
    SystemCheck,
    Models,
    Ready,
    UninstallConfirm,
    Progress,
    Finish,
}

impl PageId {
    pub fn header_for(self, action: Action, upgrade: bool) -> &'static str {
        if upgrade && action == Action::Install {
            match self {
                Self::SystemCheck => return strings::UPGRADE_HEADER,
                Self::Ready => return strings::READY_HEADER_UPGRADE,
                Self::Progress => return strings::PROGRESS_HEADER_UPGRADE,
                Self::Finish => return strings::FINISH_HEADER_UPGRADE,
                _ => {}
            }
        }
        self.header_title(action)
    }

    pub fn header_title(self, action: Action) -> &'static str {
        match self {
            Self::Language => strings::WINDOW_TITLE,
            Self::Choose => strings::CHOOSE_HEADER,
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

pub fn show_system_check(
    action: Action,
    fresh_install: bool,
    hardware_warns: bool,
    choice: InstallChoice,
) -> bool {
    action == Action::Install
        && (fresh_install || hardware_warns || choice == InstallChoice::Refuse)
}

pub fn pages_for_upgrade() -> Vec<PageId> {
    vec![PageId::SystemCheck, PageId::Ready, PageId::Progress, PageId::Finish]
}

pub fn pages_for(action: Action, system_check: bool) -> Vec<PageId> {
    let mut pages = pages_for_action(action).to_vec();
    if system_check && action == Action::Install {
        pages.insert(1, PageId::SystemCheck);
    }
    pages
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartChoice {
    Upgrade,
    Full,
    Uninstall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WizardButtons {
    pub back: bool,
    pub next: bool,
    pub finish: bool,
    pub cancel: bool,
    pub next_label: Option<&'static str>,
    pub cancel_label: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WizardInit {
    pub action: Action,
    pub existing_model_mode: Option<ModelMode>,
    pub cli_model_mode: Option<ModelMode>,
    pub cli_delete_data: bool,
    pub cli_keep_models: bool,
    pub cli_no_run: bool,
    pub licence_found: bool,
    pub fresh_install: bool,
    pub windows_build: u32,
    pub hardware_warns: bool,
    pub installed_edition: Edition,
    pub cli_edition: Option<Edition>,
    pub upgrade_detected: bool,
    pub installed: bool,
    pub kept_data: bool,
    pub data_only: bool,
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
            upgrade_detected: false,
            installed: false,
            kept_data: false,
            data_only: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WizardModel {
    pub action: Action,
    pub licence_found: bool,
    pub licence_accepted: bool,
    pub model_mode: ModelMode,
    pub start_after: bool,
    pub delete_data: bool,
    pub keep_models: bool,
    pub delete_understood: bool,
    pub current_step: Option<Step>,
    pub swap_started: bool,
    pub work_done: bool,
    pub edition: Edition,
    pub install_choice: InstallChoice,
    pub edition_locked: bool,
    pub upgrade: bool,
    pub can_upgrade: bool,
    pub installed: bool,
    pub kept_data: bool,
    pub data_only: bool,
    pub start: StartChoice,
}

impl WizardModel {
    pub fn new(init: WizardInit) -> Self {
        let model_mode = match init.action {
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
        let upgrade = init.action == Action::Install && !fresh && init.upgrade_detected;
        let edition = match init.cli_edition {
            Some(e) => e,
            None if fresh => preselected_edition(init.windows_build, init.hardware_warns),
            None => init.installed_edition,
        };
        let edition = if fresh && install_choice != InstallChoice::Both {
            Edition::Lite
        } else {
            edition
        };
        Self {
            edition,
            install_choice,
            edition_locked: !fresh && !upgrade && !init.installed && !init.kept_data && init.cli_edition.is_none(),
            upgrade,
            can_upgrade: upgrade,
            installed: init.installed,
            kept_data: init.kept_data,
            data_only: init.data_only && !init.installed,
            start: if upgrade { StartChoice::Upgrade } else { StartChoice::Full },
            action: init.action,
            licence_found: init.licence_found,
            licence_accepted: false,
            model_mode,
            start_after: !init.cli_no_run,
            // PRIVACY: Uninstall defaults to keeping user data; destructive deletion always requires fresh UI confirmation.
            delete_data: init.cli_delete_data,
            keep_models: init.cli_delete_data && init.cli_keep_models,
            delete_understood: false,
            current_step: None,
            swap_started: false,
            work_done: false,
        }
    }

    pub fn choose_start(&mut self, start: StartChoice) {
        if start == StartChoice::Upgrade && !self.can_upgrade {
            return;
        }
        self.start = start;
        self.upgrade = start == StartChoice::Upgrade;
        self.action = match start {
            StartChoice::Uninstall => Action::Uninstall,
            StartChoice::Upgrade | StartChoice::Full => Action::Install,
        };
        if self.deletes_only_data() {
            self.choose_uninstall(true, true);
        }
    }

    pub fn deletes_only_data(&self) -> bool {
        self.data_only && self.action == Action::Uninstall
    }

    pub fn header(&self, page: PageId) -> &'static str {
        match page {
            PageId::Choose if self.data_only => strings::CHOOSE_HEADER_DATA_ONLY,
            PageId::UninstallConfirm if self.deletes_only_data() => strings::DELETE_DATA_HEADER,
            PageId::Progress if self.deletes_only_data() => strings::PROGRESS_HEADER_DELETE_DATA,
            PageId::Finish if self.deletes_only_data() => strings::FINISH_HEADER_DELETE_DATA,
            _ => page.header_for(self.action, self.upgrade),
        }
    }

    pub fn finish_message(&self, outcome: &Outcome) -> FinishMessage {
        let mut msg = format_finish_outcome(self.action, outcome);
        if self.deletes_only_data()
            && let Outcome::Uninstalled { data_left, .. } = outcome
        {
            (msg.header, msg.summary) = if data_left.is_empty() {
                (strings::FINISH_HEADER_DELETE_DATA, strings::FINISH_DATA_DELETED.to_string())
            } else {
                (strings::DELETE_DATA_HEADER, strings::FINISH_DATA_NOT_ALL_DELETED.to_string())
            };
        }
        msg
    }

    pub fn pages_from_start(&self, system_check: bool) -> Vec<PageId> {
        let mut pages = vec![PageId::Language];
        if self.installed || self.data_only {
            pages.push(PageId::Choose);
        }
        pages.extend(match self.start {
            StartChoice::Upgrade => pages_for_upgrade(),
            StartChoice::Full => pages_for(Action::Install, system_check || self.installed || self.kept_data),
            StartChoice::Uninstall => pages_for(Action::Uninstall, false),
        });
        pages
    }

    // PRIVACY: The tick confirms the warning shown for one choice, so another choice needs a new tick.
    pub fn choose_uninstall(&mut self, delete_data: bool, keep_models: bool) {
        if (self.delete_data, self.keep_models) != (delete_data, keep_models) {
            self.delete_understood = false;
        }
        self.delete_data = delete_data;
        self.keep_models = keep_models;
    }

    pub fn can_cancel(&self) -> bool {
        if self.work_done {
            return false;
        }
        match self.current_step {
            Some(Step::DownloadingModels | Step::CheckingSpeed) => true,
            _ => !self.swap_started,
        }
    }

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

    pub fn buttons_for(&self, page: PageId) -> WizardButtons {
        match page {
            PageId::Language | PageId::Choose => WizardButtons {
                back: page == PageId::Choose,
                next: true,
                finish: false,
                cancel: true,
                next_label: None,
                cancel_label: None,
            },
            PageId::Licence => WizardButtons {
                back: false,
                next: self.licence_found && self.licence_accepted,
                finish: false,
                cancel: true,
                next_label: None,
                cancel_label: None,
            },
            PageId::SystemCheck => WizardButtons {
                back: !self.upgrade,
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
                next_label: Some(if self.upgrade {
                    strings::BTN_UPGRADE
                } else {
                    strings::BTN_INSTALL
                }),
                cancel_label: None,
            },
            PageId::UninstallConfirm => WizardButtons {
                back: false,
                // PRIVACY: Block Uninstall whenever delete_data is chosen until the user confirms understanding.
                next: !self.delete_data || self.delete_understood,
                finish: false,
                cancel: true,
                next_label: Some(if self.deletes_only_data() {
                    strings::BTN_DELETE
                } else {
                    strings::BTN_UNINSTALL
                }),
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

    pub fn edition_for_install(&self) -> Option<Edition> {
        let full_blocked = (self.upgrade || self.installed || self.kept_data)
            && self.edition == Edition::Full
            && self.install_choice != InstallChoice::Both;
        (!self.edition_locked && !full_blocked).then_some(self.edition)
    }

    pub fn full_edition_enabled(&self) -> bool {
        !self.edition_locked && self.install_choice == InstallChoice::Both
    }

    pub fn lite_edition_enabled(&self) -> bool {
        !self.edition_locked && self.install_choice != InstallChoice::Refuse
    }

    pub fn pick_edition(&mut self, control_id: u16) {
        match edition_from_radio(control_id) {
            Some(Edition::Full) if self.full_edition_enabled() => self.edition = Edition::Full,
            Some(Edition::Lite) if self.lite_edition_enabled() => self.edition = Edition::Lite,
            _ => {}
        }
    }

    pub fn show_delete_warning(&self) -> bool {
        self.delete_data
    }
}

pub fn model_mode_from_radio(control_id: u16) -> Option<ModelMode> {
    match control_id {
        IDC_MODELS_FULL => Some(ModelMode::Full),
        IDC_MODELS_MINIMAL => Some(ModelMode::Minimal),
        IDC_MODELS_LATER => Some(ModelMode::Later),
        _ => None,
    }
}

pub fn edition_from_radio(control_id: u16) -> Option<Edition> {
    match control_id {
        IDC_SYSCHECK_FULL => Some(Edition::Full),
        IDC_SYSCHECK_LITE => Some(Edition::Lite),
        _ => None,
    }
}

pub fn radio_from_edition(edition: Edition) -> u16 {
    match edition {
        Edition::Full => IDC_SYSCHECK_FULL,
        Edition::Lite => IDC_SYSCHECK_LITE,
    }
}

#[derive(Debug, Default)]
pub struct PlannedSelections {
    pub full: Option<br_fetch::Selection>,
    pub lite: Option<br_fetch::Selection>,
}

impl PlannedSelections {
    pub fn build(mut plan: impl FnMut(bool) -> br_fetch::Selection) -> Self {
        Self {
            full: Some(plan(false)),
            lite: Some(plan(true)),
        }
    }

    pub fn for_edition(&self, edition: Edition) -> Option<&br_fetch::Selection> {
        match edition {
            Edition::Full => self.full.as_ref(),
            Edition::Lite => self.lite.as_ref(),
        }
    }
}

pub fn lite_model_mode_from_radio(control_id: u16, current: ModelMode) -> Option<ModelMode> {
    match control_id {
        IDC_MODELS_FULL if current == ModelMode::Later => Some(ModelMode::Minimal),
        IDC_MODELS_FULL => Some(current),
        IDC_MODELS_LATER => Some(ModelMode::Later),
        _ => None,
    }
}

pub fn models_radio_for(mode: ModelMode, edition: Edition) -> u16 {
    match (edition, mode) {
        (Edition::Lite, ModelMode::Later) => IDC_MODELS_LATER,
        (Edition::Lite, _) => IDC_MODELS_FULL,
        (Edition::Full, m) => radio_from_model_mode(m),
    }
}

pub fn radio_from_model_mode(mode: ModelMode) -> u16 {
    match mode {
        ModelMode::Full => IDC_MODELS_FULL,
        ModelMode::Minimal => IDC_MODELS_MINIMAL,
        ModelMode::Later => IDC_MODELS_LATER,
    }
}

pub fn scale_progress(done: u64, total: u64) -> u32 {
    if total == 0 {
        return 1000;
    }
    let clamped = done.min(total);
    ((clamped as u128 * 1000) / total as u128) as u32
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishMessage {
    pub header: &'static str,
    pub summary: String,
    pub detail: String,
}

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
            ..
        } => FinishMessage {
            header,
            summary: if *reboot_required {
                strings::FINISH_UNINSTALLED_REBOOT.to_string()
            } else {
                strings::FINISH_UNINSTALLED.to_string()
            },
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
            data_left,
        } => FinishMessage {
            header,
            summary: if *reboot_required {
                strings::FINISH_UNINSTALLED_REBOOT.to_string()
            } else {
                strings::FINISH_UNINSTALLED.to_string()
            },
            detail: [
                (!data_left.is_empty()).then(|| strings::finish_uninstalled_data_left(data_left) + "\r\n"),
                (!data_left.exports.is_empty())
                    .then(|| strings::finish_uninstalled_exports(&data_left.exports) + "\r\n"),
                data_folder_kept
                    .as_deref()
                    .map(|h| strings::finish_uninstalled_data_kept(h) + " "),
                models_kept
                    .as_deref()
                    .map(strings::finish_uninstalled_models_kept),
            ]
            .into_iter()
            .flatten()
            .collect::<String>()
            .trim_end()
            .to_string(),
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
        ModelsResult::LoadsLater => strings::FINISH_MODELS_LATER.to_string(),
        ModelsResult::Cancelled => strings::FINISH_MODELS_CANCELLED.to_string(),
        ModelsResult::Failed(reason) => strings::finish_models_failed(reason),
    }
}

pub fn format_finish_error(err: &InstallError) -> FinishMessage {
    match err {
        InstallError::Cancelled => FinishMessage {
            header: strings::FINISH_HEADER_CANCELLED,
            summary: strings::FINISH_CANCELLED.to_string(),
            detail: String::new(),
        },
        InstallError::InUse { .. } => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: strings::error_summary(err),
            detail: strings::HINT_IN_USE.to_string(),
        },
        InstallError::NotEnoughSpace { needed, available } => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: strings::error_summary(err),
            detail: strings::hint_not_enough_space(*needed, *available),
        },
        InstallError::Downgrade {
            installed,
            incoming,
        } => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: strings::error_summary(err),
            detail: strings::hint_downgrade(installed, incoming),
        },
        InstallError::AlreadyRunning => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: strings::error_summary(err),
            detail: strings::HINT_ALREADY_RUNNING.to_string(),
        },
        InstallError::Payload(_) => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: strings::error_summary(err),
            detail: strings::HINT_PAYLOAD.to_string(),
        },
        InstallError::Models(_) => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: strings::error_summary(err),
            detail: strings::HINT_MODELS.to_string(),
        },
        InstallError::Integrity(_) => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: strings::error_summary(err),
            detail: strings::HINT_INTEGRITY.to_string(),
        },
        InstallError::DataLeft { left, .. } => FinishMessage {
            header: strings::FINISH_HEADER_ERROR,
            summary: strings::error_summary(err),
            detail: left.clone(),
        },
        InstallError::Other(_)
        | InstallError::Usage(_)
        | InstallError::UnsupportedWindows(_)
        | InstallError::Io { .. } => {
            FinishMessage {
                header: strings::FINISH_HEADER_ERROR,
                summary: strings::error_summary(err),
                detail: String::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn data_left_on_the_pc_does_not_lock_the_edition() {
        let _why = br_testwhy::why!("F4 0.8.0 Lite sandbox: with only the data left the System page said that an upgrade keeps the installed edition, although nothing was installed, so Full could not be chosen; the kept edition is preselected and can be changed");
        let init = WizardInit {
            fresh_install: false,
            kept_data: true,
            windows_build: 26100,
            installed_edition: Edition::Lite,
            ..Default::default()
        };
        let mut m = WizardModel::new(init);
        assert!(!m.edition_locked && m.edition == Edition::Lite);
        assert!(m.pages_from_start(false).contains(&PageId::SystemCheck));
        m.pick_edition(IDC_SYSCHECK_FULL);
        assert_eq!(Some(Edition::Full), m.edition_for_install());
        let old = WizardModel::new(WizardInit { windows_build: 19045, installed_edition: Edition::Full, ..init });
        assert_eq!(None, old.edition_for_install(), "Windows 10 keeps the edition of the data");
        assert!(WizardModel::new(WizardInit { kept_data: false, ..init }).edition_locked);
    }

    #[test]
    fn page_order_matches_action() {
        let _why = br_testwhy::why!("documented: wizard page sequences for Install, Modify, and Uninstall actions (agents.md 3.9)");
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
        let _why = br_testwhy::why!("documented: System Check page appears only on Install with stage 1 issues and reports 6-core and 12-GB thresholds (agents.md 3.9)");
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
        let lines = strings::hw_issue_lines(&[
            crate::hwcheck::HwIssue::FewCores(4),
            crate::hwcheck::HwIssue::LowRam(8 * 1024),
        ]);
        assert_eq!(
            lines,
            "\u{2022} 4 CPU cores. We recommend 6 or more.\r\n\u{2022} 8 GB of memory. We recommend 12 GB or more."
        );
    }

    #[test]
    fn a_refused_windows_does_not_say_you_can_still_install() {
        let _why = br_testwhy::why!("0.8.0 round 5: on Windows build 18363 Setup refused to install and said below it that BetterRecall can still be installed; the hardware note is left out there");
        let issues = [crate::hwcheck::HwIssue::FewCores(4)];
        assert_eq!(None, strings::syscheck_warning(&issues, false));
        assert!(strings::syscheck_warning(&issues, true).unwrap().contains("You can still install"));
        assert_eq!(None, strings::syscheck_warning(&[], true));
    }

    #[test]
    fn deleting_everything_names_a_models_folder_elsewhere() {
        let _why = br_testwhy::why!("0.8.0 round 5: uninstall with data also deleted BetterRecall's models in a folder elsewhere and did not say so; the warning names that folder");
        let dir = std::path::Path::new(r"D:\Models");
        let all = strings::uninstall_warning(false, Some(dir));
        assert!(all.starts_with(strings::UNINSTALL_WARNING) && all.contains(r"D:\Models"), "{all}");
        assert_eq!(strings::UNINSTALL_WARNING, strings::uninstall_warning(false, None));
        assert_eq!(strings::UNINSTALL_WARNING_KEEP_MODELS, strings::uninstall_warning(true, Some(dir)));
    }

    #[test]
    fn default_selections_match_spec() {
        let _why = br_testwhy::why!("documented: Install defaults to Minimal and unaccepted licence, Modify keeps stored mode, Uninstall defaults to keeping data (PRIVACY model.rs:194, agents.md 3.9)");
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
        let _why = br_testwhy::why!("documented: Licence page blocks Next until licence text is loaded and explicitly accepted (agents.md 3.9)");
        let mut m = WizardModel::new(WizardInit {
            licence_found: true,
            ..Default::default()
        });
        assert!(!m.buttons_for(PageId::Licence).next);
        assert!(!m.buttons_for(PageId::Licence).back);
        assert!(m.buttons_for(PageId::Licence).cancel);

        m.licence_accepted = true;
        assert!(m.buttons_for(PageId::Licence).next);

        let mut missing = WizardModel::new(WizardInit {
            licence_found: false,
            ..Default::default()
        });
        missing.licence_accepted = true;
        assert!(!missing.buttons_for(PageId::Licence).next);
    }

    #[test]
    fn uninstall_confirm_requires_understanding_when_deleting_data() {
        let _why = br_testwhy::why!("documented: Uninstall blocks proceeding when delete_data is selected until the user confirms understanding (PRIVACY model.rs:266)");
        let mut m = WizardModel::new(WizardInit {
            action: Action::Uninstall,
            ..Default::default()
        });
        assert!(!m.show_delete_warning());
        let b = m.buttons_for(PageId::UninstallConfirm);
        assert!(b.next);
        assert_eq!(b.next_label, Some(strings::BTN_UNINSTALL));

        m.delete_data = true;
        assert!(m.show_delete_warning());
        assert!(!m.buttons_for(PageId::UninstallConfirm).next);

        m.delete_understood = true;
        assert!(m.buttons_for(PageId::UninstallConfirm).next);
    }

    #[test]
    fn data_left_after_an_uninstall_can_be_deleted_from_setup() {
        let _why = br_testwhy::why!("PRIVACY / W2: after an uninstall that kept the data, Setup offered only an install, so the data could not be deleted with it; Setup asks what to do, and deleting needs the same tick as in an uninstall");
        let mut m = WizardModel::new(WizardInit { data_only: true, fresh_install: false, ..Default::default() });
        assert_eq!(StartChoice::Full, m.start);
        assert_eq!([PageId::Language, PageId::Choose, PageId::Licence], m.pages_from_start(false)[..3]);
        m.choose_start(StartChoice::Uninstall);
        assert_eq!(
            vec![PageId::Language, PageId::Choose, PageId::UninstallConfirm, PageId::Progress, PageId::Finish],
            m.pages_from_start(false)
        );
        assert!(m.delete_data && m.keep_models, "r5 uninstaller 4: Delete everything was selected first, so the models went too");
        let b = m.buttons_for(PageId::UninstallConfirm);
        assert!(!b.next && b.next_label == Some(strings::BTN_DELETE));
        m.delete_understood = true;
        assert!(m.buttons_for(PageId::UninstallConfirm).next);
        assert_eq!(strings::DELETE_DATA_HEADER, m.header(PageId::UninstallConfirm));
        assert_eq!(strings::CHOOSE_HEADER_DATA_ONLY, m.header(PageId::Choose), "F3: the title said that BetterRecall is already installed");
        assert_eq!(strings::CHOOSE_HEADER, WizardModel::new(WizardInit { installed: true, ..Default::default() }).header(PageId::Choose));
        let done = |data_left| Outcome::Uninstalled {
            reboot_required: false,
            data_folder_kept: None,
            models_kept: None,
            data_kept: None,
            data_left,
        };
        assert_eq!(strings::FINISH_DATA_DELETED, m.finish_message(&done(Default::default())).summary);
        let left = crate::install::DataLeft { tpm_key: true, ..Default::default() };
        assert_eq!(strings::FINISH_DATA_NOT_ALL_DELETED, m.finish_message(&done(left)).summary);
        m.choose_start(StartChoice::Full);
        assert_eq!(Action::Install, m.action);

        let fresh = WizardModel::new(WizardInit::default());
        assert!(!fresh.pages_from_start(false).contains(&PageId::Choose), "a new PC goes straight on");
    }

    #[test]
    fn another_uninstall_choice_needs_a_new_tick_s20_c19() {
        let _why = br_testwhy::why!("s20 C19: a tick given for deleting data but keeping the models also armed Delete everything; choosing another option clears the tick");
        let mut m = WizardModel::new(WizardInit {
            action: Action::Uninstall,
            ..Default::default()
        });
        m.choose_uninstall(true, true);
        m.delete_understood = true;
        m.choose_uninstall(true, true);
        assert!(m.buttons_for(PageId::UninstallConfirm).next);

        m.choose_uninstall(true, false);
        assert!(!m.buttons_for(PageId::UninstallConfirm).next);

        m.delete_understood = true;
        m.choose_uninstall(false, false);
        m.choose_uninstall(true, false);
        assert!(!m.buttons_for(PageId::UninstallConfirm).next);
    }

    #[test]
    fn progress_cancel_allowed_until_swap_and_finish_only_finish() {
        let _why = br_testwhy::why!("a120a1a (F4): Cancel disables at Swapping point of no return, becomes Stop download / Skip check during models/speed, Finish hides Cancel");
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

        m.on_step(Step::DownloadingModels);
        assert!(m.can_cancel());
        assert!(m.buttons_for(PageId::Progress).cancel);
        assert_eq!(
            m.buttons_for(PageId::Progress).cancel_label,
            Some(strings::BTN_STOP_DOWNLOAD)
        );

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
    fn finish_messages_cover_success_cancel_and_common_errors() {
        let _why = br_testwhy::why!("7f89c0e (N10): Finish page showed raw download URLs and repeated error causes; short_failure_reason trims URLs and dedups causes");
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
    fn catalog_sizes_and_download_progress_formatting() {
        let _why = br_testwhy::why!("c844b06 (N11): Models labels use planned selection sizes, Minimal names removals (a120a1a C2), and Uninstall Finish names kept folders (84fe146 V38)");
        use std::time::Duration;

        let cat = br_fetch::Catalog::embedded().expect("embedded catalog");
        assert_eq!(
            strings::model_mode_radio_label(ModelMode::Full, Some(&cat), None),
            "Full (about 5.4 GB)"
        );
        assert_eq!(
            strings::model_mode_radio_label(ModelMode::Minimal, Some(&cat), None),
            "Minimal (about 2.0 GB)"
        );
        assert_eq!(
            strings::model_mode_radio_label(ModelMode::Later, Some(&cat), None),
            "Install models later"
        );
        let intel = br_fetch::HardwareProfile {
            intel_cpu: true,
            ..Default::default()
        };
        let mut planned = br_fetch::Selection::default();
        crate::install::apply_setup_selection(&mut planned, &intel, Some(&cat), false);
        assert!(!planned.exclude_files.contains_key("ocr"), "every OCR variant is downloaded");
        let full = crate::install::set_download_bytes(&cat, br_fetch::ModelSet::Full, Some(&planned));
        let siglip = cat.component(br_fetch::selection::SIGLIP).map_or(0, |c| c.bytes);
        assert!(
            full + siglip <= cat.bytes_for(br_fetch::ModelSet::Full) && full > 2_500_000_000,
            "Full on an Intel PC without SigLIP: {full}"
        );
        assert!(
            strings::model_mode_radio_label(ModelMode::Full, Some(&cat), Some(&planned))
                .starts_with("Full (about ")
        );

        let prog = strings::format_download_progress(
            50_000_000,
            200_000_000,
            Duration::from_secs(2),
        );
        assert!(prog.contains("50.0 MB / 200.0 MB"));
        assert!(prog.contains("25.0 MB/s"));

        let notice = strings::modify_removal_notice(
            &["whisper-large-v3-turbo", "siglip2-base"],
            2_900_000_000,
        );
        assert!(notice.contains("whisper-large-v3-turbo"));
        assert!(notice.contains("siglip2-base"));
        assert!(notice.contains("2.9 GB"));

        let mut m = WizardModel::new(WizardInit {
            action: Action::Modify,
            ..Default::default()
        });
        m.on_step(Step::DownloadingModels);
        assert!(m.can_cancel());
        m.on_step(Step::RemovingModels);
        assert!(!m.can_cancel());

        let kept = format_finish_outcome(
            Action::Uninstall,
            &Outcome::Uninstalled {
                reboot_required: false,
                data_folder_kept: Some(PathBuf::from(r"C:\dev\home")),
                models_kept: None,
                data_kept: None,
                data_left: Default::default(),
            },
        );
        assert!(kept.detail.contains(r"C:\dev\home"));
        let models = format_finish_outcome(
            Action::Uninstall,
            &Outcome::Uninstalled {
                reboot_required: false,
                data_folder_kept: None,
                models_kept: Some(PathBuf::from(r"C:\dev\home\models")),
                data_kept: None,
                data_left: Default::default(),
            },
        );
        assert!(models.detail.contains(r"C:\dev\home\models"));
        assert!(!models.detail.contains("were not created"));
        let keep = format_finish_outcome(
            Action::Uninstall,
            &Outcome::Uninstalled {
                reboot_required: false,
                data_folder_kept: None,
                models_kept: None,
                data_kept: Some(PathBuf::from(r"C:\dev\home")),
                data_left: Default::default(),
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
                data_left: Default::default(),
            },
        );
        assert_eq!(
            r"Your data is still in C:\dev\home and your models in D:\models.",
            keep_custom.detail
        );
    }

    #[test]
    fn ready_summary_matches_models_label_for_same_plan() {
        let _why = br_testwhy::why!("238b1bd (S6): Ready page summed all catalog variants and showed larger sizes than Models page; both must use planned edition selection");
        let cat = br_fetch::Catalog::embedded().expect("embedded catalog");
        let none = std::path::Path::new("K:/__br_no_such_dir__");
        let intel = br_fetch::HardwareProfile {
            intel_cpu: true,
            ..Default::default()
        };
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
        let plans = PlannedSelections::build(|lite| {
            crate::install::planned_selection(none, &intel, none, lite, Some(&cat))
        });
        assert_ne!(
            strings::ready_models_summary(ModelMode::Full, Some(&cat), None),
            strings::ready_models_summary(ModelMode::Full, Some(&cat), plans.for_edition(Edition::Full))
        );
    }

    #[test]
    fn planned_follows_chosen_edition() {
        let _why = br_testwhy::why!("238b1bd (S6): planned selection follows the chosen edition on upgrade and keeps both OCR recogniser families (6d3b2ed)");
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
        assert!(!chosen.contains("rec-br.int8.onnx"), "{chosen:?}");
        let installed = ex(plans.for_edition(Edition::Full));
        assert_eq!(chosen, installed, "both editions keep both recogniser families");
    }

    #[test]
    fn planned_ocr_selection_fresh_install_profiles_and_editions() {
        let _why = br_testwhy::why!("38df243: Setup fetches all OCR variants until the benchmark picks (6d3b2ed) while ocr_models::wanted_files matches PC capabilities");
        use std::collections::BTreeSet;

        let cat = br_fetch::Catalog::embedded().expect("embedded catalog");
        let none = std::path::Path::new("K:/__br_no_such_dir__");
        let set = |items: &[&str]| -> BTreeSet<String> {
            items.iter().map(|s| (*s).to_string()).collect()
        };

        let igpu = br_fetch::HardwareProfile {
            intel_cpu: true,
            intel_gpu: true,
            ..Default::default()
        };
        assert_eq!(
            vec!["rec-br.int8.onnx", "rec-br.onnx", "rec-br-lite.int8.onnx", "rec-br-lite.onnx", "dict-2.txt", "dict-vi.txt"],
            br_contracts::ocr_models::wanted_files("auto", "auto", "auto", false, false, true)
        );
        let cpu = br_fetch::HardwareProfile::default();
        assert_eq!(
            vec!["rec-br.int8.onnx", "rec-br-lite.int8.onnx", "dict-2.txt", "dict-vi.txt"],
            br_contracts::ocr_models::wanted_files("auto", "auto", "auto", false, false, false)
        );
        for profile in [&igpu, &cpu] {
            for lite in [false, true] {
                let planned = crate::install::planned_selection(none, profile, none, lite, Some(&cat));
                let ex = planned.exclude_files.get("ocr").cloned().unwrap_or_default();
                assert_eq!(ex, set(&[]), "Setup fetches every OCR version until the benchmark picks");
            }
        }
    }

    #[test]
    fn edition_preselection_and_system_check_page() {
        let _why = br_testwhy::why!("documented: edition preselection, Windows 10 Lite-only floor, build <19041 refusal, and upgrade edition lock (agents.md 3.9)");
        use br_contracts::Edition;
        use br_contracts::edition::InstallChoice;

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

        let old = WizardModel::new(WizardInit {
            windows_build: 18363,
            ..Default::default()
        });
        assert!(!old.buttons_for(PageId::SystemCheck).next);
        assert!(!old.lite_edition_enabled());

        let mut m = WizardModel::new(WizardInit {
            windows_build: 22631,
            ..Default::default()
        });
        m.pick_edition(radio_from_edition(Edition::Lite));
        assert_eq!(Some(Edition::Lite), m.edition_for_install());
        m.pick_edition(IDC_SYSCHECK_FULL);
        assert_eq!(Edition::Full, m.edition);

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

        assert!(show_system_check(Action::Install, true, false, InstallChoice::Both));
        assert!(!show_system_check(Action::Install, false, false, InstallChoice::Both));
        assert!(show_system_check(Action::Install, false, true, InstallChoice::Both));
        assert!(show_system_check(Action::Install, false, false, InstallChoice::Refuse));
        assert!(!show_system_check(Action::Modify, true, true, InstallChoice::Refuse));
        assert!(!show_system_check(Action::Uninstall, true, true, InstallChoice::Both));
    }

    #[test]
    fn lite_models_page_radios() {
        let _why = br_testwhy::why!("documented: Lite Models page maps radio IDs to Lite/Later without Minimal and formats Lite labels (agents.md 3.9)");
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
    fn setup_brings_back_both_ner_builds() {
        let _why = br_testwhy::why!("6d3b2ed: Setup clears prior NER exclusions so both full and int8 NER builds are present for the benchmark");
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

        let mut sel = br_fetch::Selection::default();
        sel.exclude("ner", Some(&["model.onnx".to_string()]));
        let intel = br_fetch::HardwareProfile::default();
        crate::install::apply_setup_selection(&mut sel, &intel, Some(&cat), false);
        assert!(!sel.exclude_files.contains_key("ner"), "both NER builds come back for the benchmark");
    }
}
