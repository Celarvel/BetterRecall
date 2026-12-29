// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Setup's UI strings (English source, translated by `lang`) and catalog-backed model size labels.

use std::path::{Path, PathBuf};
use std::time::Duration;

use br_fetch::{Catalog, ModelSet};

use crate::error::InstallError;
use crate::hwcheck::{self, HwIssue};
use crate::install::{DataLeft, ModelMode};
use crate::lang::{decimal, t, tf};
use crate::progress::Step;

pub const WINDOW_TITLE: &str = "BetterRecall Setup";

pub fn window_title() -> String {
    if br_integrity::is_eval_build() {
        format!("{WINDOW_TITLE} ({})", br_integrity::EVAL_OWNER)
    } else {
        WINDOW_TITLE.to_string()
    }
}

pub const LANGUAGE_LABEL: &str = "Language";
pub const LANGUAGE_NOTE: &str = "Setup and BetterRecall use this language. You can change it later in Settings.";
pub const BTN_DARK_THEME: &str = "Dark theme";
pub const BTN_LIGHT_THEME: &str = "Light theme";

pub const CHOOSE_HEADER: &str = "BetterRecall Is Already Installed";
pub const CHOOSE_HEADER_DATA_ONLY: &str = "BetterRecall Data Found";
pub const CHOOSE_UPGRADE_DESC: &str = "Keeps your data, settings and models.";
pub const CHOOSE_FULL: &str = "Full setup";
pub const CHOOSE_FULL_DESC: &str =
    "Installs again and lets you choose the edition and the models. Your data and settings are kept.";
pub const CHOOSE_UNINSTALL_DESC: &str = "Removes BetterRecall. You choose what happens to your data next.";

pub const CHOOSE_INSTALL: &str = "Install BetterRecall";
pub const CHOOSE_INSTALL_DESC: &str = "Uses the data and settings that are still on this PC.";
pub const CHOOSE_DELETE_DATA: &str = "Delete my data";
pub const CHOOSE_DELETE_DATA_DESC: &str = "Deletes the BetterRecall data on this PC. The app is not installed.";
pub const DELETE_DATA_HEADER: &str = "Delete BetterRecall Data";
pub const PROGRESS_HEADER_DELETE_DATA: &str = "Deleting Data";
pub const FINISH_HEADER_DELETE_DATA: &str = "Data Deleted";
pub const FINISH_DATA_DELETED: &str = "The BetterRecall data has been deleted.";
pub const FINISH_DATA_NOT_ALL_DELETED: &str = "Some BetterRecall data could not be deleted.";
pub const BTN_DELETE: &str = "Delete";

pub fn choose_data_only(home: &Path) -> String {
    tf("BetterRecall is not installed, but its data is still on this PC: {0}", &[&home.display()])
}

pub fn choose_upgrade_label(incoming: &str) -> String {
    tf("Upgrade to {0}", &[&incoming])
}

pub fn choose_installed(version: &str, dir: &Path) -> String {
    [
        tf("Installed version: {0}", &[&version]),
        tf("Install folder: {0}", &[&dir.display()]),
    ]
    .join("\r\n")
}

pub fn step_of(step: usize, steps: usize) -> String {
    tf("Step {0} of {1}", &[&step, &steps])
}

pub fn tour_counter(slide: usize, slides: usize) -> String {
    tf("{0} of {1}", &[&slide, &slides])
}

pub const LICENCE_HEADER: &str = "Licence Agreement";
pub const LICENCE_WELCOME: &str =
    "Welcome to BetterRecall Setup. Please review the licence agreement before continuing.";
pub const LICENCE_MISSING: &str = "Licence text not found in this installer.";
pub const LICENCE_THIRD_PARTY: &str =
    r"Third-party licences are listed in LICENSES\third-party\README.txt in the install folder.";
pub const LICENCE_ACCEPT: &str = "I accept the licence";

pub const SYSCHECK_HEADER: &str = "System Check";
pub const SYSCHECK_INTRO: &str = "This PC is below what BetterRecall is built for:";
pub const SYSCHECK_NOTE: &str = "You can still install BetterRecall, but the experience is not guaranteed. Expect a performance impact while it records and searches.";

pub fn syscheck_warning(issues: &[HwIssue], can_install: bool) -> Option<String> {
    (can_install && !issues.is_empty())
        .then(|| format!("{}\r\n{}\r\n\r\n{}", t(SYSCHECK_INTRO), hw_issue_lines(issues), t(SYSCHECK_NOTE)))
}

pub const SYSCHECK_EDITION_FULL: &str = "BetterRecall (full)";
pub const SYSCHECK_EDITION_FULL_DESC: &str =
    "Everything, including search by picture, sound, and instant replay, which keeps the last 2 minutes of screen and sound in memory.";
pub const SYSCHECK_EDITION_LITE: &str = "BetterRecall Lite";
pub const SYSCHECK_EDITION_LITE_DESC: &str = "What Windows Recall does: screen snapshots, text search and security. Smaller download, for older or slower PCs. By default it reads only Latin script, Chinese and Japanese.";
pub const SYSCHECK_FULL_NEEDS_WIN11: &str = "The full edition needs Windows 11 or later.";
pub const SYSCHECK_EDITION_KEPT: &str =
    "An upgrade keeps the installed edition. Change it in BetterRecall under Settings > Models.";

pub fn hw_issue_line(issue: &HwIssue) -> String {
    let text = match issue {
        HwIssue::NoAccelerator => t("No Intel NPU and no dedicated graphics card. The AI would run on the CPU or the built-in graphics.").to_string(),
        HwIssue::WeakGpu { name, tflops } => tf(
            "{0}: about {1} TFLOPS. BetterRecall needs about {2} TFLOPS or more.",
            &[name, &decimal(*tflops, 1), &decimal(hwcheck::WEAK_GPU_TFLOPS, 1)],
        ),
        HwIssue::FewCores(n) => tf(
            "{0} CPU cores. {1} or more are recommended.",
            &[n, &hwcheck::MIN_CORES],
        ),
        HwIssue::LowRam(mb) => tf(
            "{0} GB of memory. {1} GB or more are recommended.",
            &[&hwcheck::ram_gb(*mb), &hwcheck::MIN_RAM_GB],
        ),
    };
    format!("\u{2022} {text}")
}

pub fn speed_weak_note(check: &crate::hwcheck::SpeedCheck) -> String {
    tf(
        "Measured on this PC: the AI would keep the {0} about {1} % busy with the default settings (BetterRecall aims for {2} % or less). Expect a performance impact while it records and searches.",
        &[
            &check.device,
            &format!("{:.0}", check.share * 100.0),
            &format!("{:.0}", hwcheck::GPU_SHARE * 100.0),
        ],
    )
}

pub fn hw_issue_lines(issues: &[HwIssue]) -> String {
    issues.iter().map(hw_issue_line).collect::<Vec<_>>().join("\r\n")
}

pub const MODELS_HEADER: &str = "Choose Models";
pub const MODELS_NOTE: &str = "Models are downloaded from Hugging Face after the app is installed.";

pub const READY_HEADER: &str = "Ready to Install";
pub const READY_HEADER_UPGRADE: &str = "Ready to Upgrade";

pub const UPGRADE_HEADER: &str = "Upgrade BetterRecall";
pub const UPGRADE_EDITION_NOTE: &str =
    "You can switch between the full edition and Lite. Your data and settings are kept.";

pub const READY_CHECKING_MODELS: &str = "Checking which models to download...";

pub const UPGRADE_MODELS_NOTE: &str = "New models replace the old ones. BetterRecall keeps running while they download.";

pub fn upgrade_download_summary(remaining: u64) -> String {
    if remaining == 0 {
        t("Models to download: Nothing to download").to_string()
    } else {
        tf("Models to download: {0}", &[&format_approx_size(remaining)])
    }
}

pub fn downgrade_refused(installed: &str, incoming: &str) -> String {
    [
        tf(
            "BetterRecall {0} is installed, which is newer than this Setup ({1}).",
            &[&installed, &incoming],
        ),
        t("Use the newer installer, or uninstall BetterRecall first. Uninstalling keeps your data.").to_string(),
    ]
    .join("\r\n\r\n")
}
pub const READY_INSTALL_LABEL: &str = "Install folder:";
pub const READY_DATA_LABEL: &str = "Data folder:";
pub const READY_MODELS_LABEL: &str = "Models folder:";
pub const READY_START_CHECK: &str = "Start BetterRecall when Setup finishes";

pub const UNINSTALL_HEADER: &str = "Uninstall BetterRecall";
pub const UNINSTALL_KEEP_MODELS: &str = "Delete my data, keep the downloaded models";
pub const UNINSTALL_DELETE: &str = "Delete everything";
pub const UNINSTALL_WARNING: &str = "This permanently deletes your screen history, replays, AI chats, Recall Gate rules, settings, keys and downloaded models. It cannot be undone.";
pub const UNINSTALL_WARNING_KEEP_MODELS: &str = "This permanently deletes your screen history, replays, AI chats, Recall Gate rules, settings and keys. It cannot be undone.";
pub fn uninstall_warning(keep_models: bool, models_elsewhere: Option<&Path>) -> String {
    let text = t(if keep_models { UNINSTALL_WARNING_KEEP_MODELS } else { UNINSTALL_WARNING });
    match models_elsewhere.filter(|_| !keep_models) {
        Some(dir) => format!(
            "{text} {}",
            tf("The BetterRecall models in {0} are deleted too. Other files in that folder stay.", &[&dir.display()])
        ),
        None => text.to_string(),
    }
}

pub const UNINSTALL_UNDERSTAND: &str = "I understand";

pub const PROGRESS_HEADER_INSTALL: &str = "Installing BetterRecall";
pub const PROGRESS_HEADER_UPGRADE: &str = "Upgrading BetterRecall";
pub const PROGRESS_HEADER_MODIFY: &str = "Modifying BetterRecall";
pub const PROGRESS_HEADER_UNINSTALL: &str = "Uninstalling BetterRecall";
pub const PROGRESS_CANCELLING: &str = "Cancelling...";
pub const PROGRESS_STOPPING_DOWNLOAD: &str = "Stopping the download...";

pub const FINISH_HEADER_INSTALL: &str = "Installation Complete";
pub const FINISH_HEADER_UPGRADE: &str = "Upgrade Complete";
pub const FINISH_HEADER_MODIFY: &str = "Modify Complete";
pub const FINISH_HEADER_UNINSTALL: &str = "Uninstall Complete";
pub const FINISH_HEADER_CANCELLED: &str = "Setup Cancelled";
pub const FINISH_HEADER_ERROR: &str = "Setup Failed";

pub const BTN_INSTALL: &str = "Install";
pub const BTN_UPGRADE: &str = "Upgrade";
pub const BTN_UNINSTALL: &str = "Uninstall";
pub const BTN_NEXT: &str = "Next";
pub const BTN_BACK: &str = "Back";
pub const BTN_FINISH: &str = "Finish";
pub const BTN_CANCEL: &str = "Cancel";
pub const BTN_STOP_DOWNLOAD: &str = "Stop download";
pub const BTN_SKIP_CHECK: &str = "Skip check";
pub const PROGRESS_SKIPPING_CHECK: &str = "Skipping the speed check...";

pub const FINISH_MODIFIED: &str = "Model selection has been saved.";
pub const FINISH_UNINSTALLED: &str = "BetterRecall has been uninstalled.";
pub const FINISH_UNINSTALLED_REBOOT: &str =
    "BetterRecall has been uninstalled. A reboot is needed to remove the remaining setup files.";
pub const FINISH_CANCELLED: &str = "Setup was cancelled. Nothing was changed.";
pub const FINISH_NOTHING_TO_DO: &str = "Nothing to modify.";

pub const FINISH_MODELS_OFFLINE: &str = "Models were not downloaded because there is no internet connection. Add them later in Settings > Models or by running Setup again.";
pub const FINISH_MODELS_LATER: &str = "The new models could not be downloaded now. BetterRecall downloads them when this PC is online and uses the old ones until then.";
pub const FINISH_MODELS_CANCELLED: &str = "The model download was stopped. BetterRecall is installed and your model choice was saved. Partly downloaded models are kept: Settings > Models in the app resumes them, or run Setup again (Apps > Installed apps > Modify).";

pub const HINT_IN_USE: &str = "Quit BetterRecall from the tray and run Setup again.";
pub const HINT_ALREADY_RUNNING: &str =
    "Another BetterRecall Setup window is already open. Close it and try again.";
pub const HINT_PAYLOAD: &str =
    "The installer file may be incomplete or damaged. Download BetterRecall Setup again.";
pub const HINT_MODELS: &str = "Run Setup again (Apps > Installed apps > Modify) or open Settings > Models in the app to try again.";
pub const HINT_INTEGRITY: &str =
    "BetterRecall's files were changed or are damaged. Download BetterRecall Setup again and reinstall.";

pub fn format_approx_gb(bytes: u64) -> String {
    tf("about {0} GB", &[&decimal(bytes as f64 / 1_000_000_000.0, 1)])
}

pub fn format_approx_size(bytes: u64) -> String {
    if bytes >= 100_000_000 {
        format_approx_gb(bytes)
    } else if bytes >= 100_000 {
        tf("about {0} MB", &[&decimal(bytes as f64 / 1_000_000.0, 1)])
    } else {
        t("under 1 MB").to_string()
    }
}

pub fn modify_removal_notice(component_ids: &[&str], total_bytes: u64) -> String {
    tf(
        "Next will remove: {0} ({1}).",
        &[&component_ids.join(", "), &format_approx_size(total_bytes)],
    )
}

pub fn finish_uninstalled_models_kept(dir: &Path) -> String {
    tf("The downloaded models were kept in {0}.", &[&dir.display()])
}

pub fn finish_uninstalled_kept_all(home: &Path, models: Option<&Path>) -> String {
    match models {
        Some(m) => tf(
            "Your data is still in {0} and your models in {1}.",
            &[&home.display(), &m.display()],
        ),
        None => tf("Your data and models are still in {0}.", &[&home.display()]),
    }
}

pub fn finish_uninstalled_data_kept(home: &Path) -> String {
    tf(
        "Some files were not created by BetterRecall, so {0} was kept.",
        &[&home.display()],
    )
}

const EXPORTS_KEPT: &str = "Replay videos you exported were kept. They are not encrypted. Look in these folders and delete the ones you no longer need:";

const LEFT_FOLDERS_SHOWN: usize = 20;
const LEFT_NAMES_SHOWN: usize = 5;

pub fn finish_uninstalled_data_left(left: &DataLeft) -> String {
    let mut parts = Vec::new();
    if !left.files.is_empty() {
        parts.push(files_left(&left.files));
    }
    if !left.folders.is_empty() {
        let mut lines =
            vec![t("These folders were not deleted. Check them for BetterRecall data, they may also hold your own files:").to_string()];
        lines.extend(left.folders.iter().map(|f| f.display().to_string()));
        parts.push(lines.join("\r\n"));
    }
    if left.tpm_key {
        parts.push(t("BetterRecall's encryption key could not be deleted from this PC's security chip (TPM).").to_string());
    }
    parts.join("\r\n")
}

pub fn finish_uninstalled_exports(folders: &[PathBuf]) -> String {
    let mut lines = vec![t(EXPORTS_KEPT).to_string()];
    lines.extend(folders.iter().map(|f| f.display().to_string()));
    lines.join("\r\n")
}

fn files_left(left: &[PathBuf]) -> String {
    let mut folders: Vec<(&Path, Vec<String>)> = Vec::new();
    for path in left {
        let folder = path.parent().unwrap_or(path);
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        match folders.iter_mut().find(|(f, _)| *f == folder) {
            Some((_, names)) => names.push(name),
            None => folders.push((folder, vec![name])),
        }
    }
    let mut lines = vec![t("Some of your BetterRecall data could not be deleted:").to_string()];
    for (folder, names) in folders.iter().take(LEFT_FOLDERS_SHOWN) {
        let more = if names.len() > LEFT_NAMES_SHOWN { ", ..." } else { "" };
        let shown = names[..names.len().min(LEFT_NAMES_SHOWN)].join(", ");
        lines.push(format!("{}: {shown}{more}", folder.display()));
    }
    if folders.len() > LEFT_FOLDERS_SHOWN {
        lines.push("...".to_string());
    }
    lines.push(t("Close the programs that use it, then delete it yourself.").to_string());
    lines.join("\r\n")
}

pub fn model_mode_radio_label(
    mode: ModelMode,
    catalog: Option<&Catalog>,
    planned: Option<&br_fetch::Selection>,
) -> String {
    let size = |set| {
        catalog.map(|c| format_approx_gb(crate::install::set_download_bytes(c, set, planned)))
    };
    let (name, set) = match mode {
        ModelMode::Full => ("Full", ModelSet::Full),
        ModelMode::Minimal => ("Minimal", ModelSet::Minimal),
        ModelMode::Later => return t("Install models later").to_string(),
    };
    match size(set) {
        Some(size) => format!("{} ({size})", t(name)),
        None => t(name).to_string(),
    }
}

pub fn lite_models_radio_label(
    catalog: Option<&Catalog>,
    planned: Option<&br_fetch::Selection>,
) -> String {
    let name = t("Lite models");
    match catalog {
        Some(c) => format!(
            "{name} ({})",
            format_approx_size(crate::install::set_download_bytes(c, ModelSet::Lite, planned))
        ),
        None => name.to_string(),
    }
}

pub const LITE_MODELS_DESC: &str = "Text recognition (OCR) and text search: everything BetterRecall Lite needs.";

pub fn ready_lite_models_summary(
    mode: ModelMode,
    catalog: Option<&Catalog>,
    planned: Option<&br_fetch::Selection>,
) -> String {
    if mode == ModelMode::Later {
        return ready_models_summary(mode, catalog, planned);
    }
    let what = match catalog {
        Some(c) => format!(
            "Lite ({})",
            format_approx_size(crate::install::set_download_bytes(c, ModelSet::Lite, planned))
        ),
        None => "Lite".to_string(),
    };
    tf("Models to download: {0}", &[&what])
}

pub fn model_mode_description(mode: ModelMode) -> &'static str {
    match mode {
        ModelMode::Full => {
            "Search, OCR, privacy filters and audio transcription. Every version is downloaded, so BetterRecall can use the one that fits this PC."
        }
        ModelMode::Minimal => {
            "Search, OCR and privacy filters; no audio transcription."
        }
        ModelMode::Later => {
            "Nothing is downloaded now; add models later in the app's Settings > Models or by running Setup again from Apps > Installed apps."
        }
    }
}

pub fn ready_models_summary(
    mode: ModelMode,
    catalog: Option<&Catalog>,
    planned: Option<&br_fetch::Selection>,
) -> String {
    if mode == ModelMode::Later {
        return t("Models to download: None (install later)").to_string();
    }
    tf(
        "Models to download: {0}",
        &[&model_mode_radio_label(mode, catalog, planned)],
    )
}

pub fn format_download_progress(done: u64, total: u64, elapsed: Duration) -> String {
    let base = format!("{} / {}", format_size(done), format_size(total));
    let secs = elapsed.as_secs_f64();
    if done > 0 && secs >= 0.2 {
        let mb_per_sec = (done as f64 / 1_000_000.0) / secs;
        format!("{base} ({})", tf("{0} MB/s", &[&decimal(mb_per_sec, 1)]))
    } else {
        base
    }
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        tf("{0} GB", &[&decimal(bytes as f64 / 1_000_000_000.0, 2)])
    } else {
        tf("{0} MB", &[&decimal(bytes as f64 / 1_000_000.0, 1)])
    }
}

pub fn uninstall_keep_label(home: &Path, models_elsewhere: Option<&Path>) -> String {
    match models_elsewhere {
        Some(models) => tf(
            "Keep my data and models for a later install (data in {0}, models in {1})",
            &[&home.display(), &models.display()],
        ),
        None => tf(
            "Keep my data and models (they stay in {0} for a later install)",
            &[&home.display()],
        ),
    }
}

pub fn finish_installed(version: &str) -> String {
    finish_installed_as("BetterRecall", version)
}

pub fn finish_installed_as(product_name: &str, version: &str) -> String {
    tf("{0} {1} is installed.", &[&product_name, &version])
}

pub fn short_failure_reason(reason: &str) -> String {
    let words: Vec<String> = reason
        .split(' ')
        .map(|w| {
            let rest = w
                .strip_prefix("https://")
                .or_else(|| w.strip_prefix("http://"));
            match rest {
                Some(r) => {
                    let host = r.split('/').next().unwrap_or(r);
                    let tail = if w.ends_with(':') && !host.ends_with(':') { ":" } else { "" };
                    format!("{host}{tail}")
                }
                None => w.to_string(),
            }
        })
        .collect();
    let joined = words.join(" ");
    let mut seen: Vec<&str> = Vec::new();
    for part in joined.split(": ") {
        if !seen.contains(&part) {
            seen.push(part);
        }
    }
    seen.join(": ")
}

pub fn finish_models_failed(reason: &str) -> String {
    tf(
        "Model download did not finish ({0}). BetterRecall is installed; run Setup again (Apps > Installed apps > Modify) or open Settings > Models in the app to try again.",
        &[&short_failure_reason(reason)],
    )
}

pub fn hint_not_enough_space(needed: u64, available: u64) -> String {
    const GIB: f64 = 1_073_741_824.0;
    tf(
        "Need {0} GB of free disk space, only {1} GB available.",
        &[
            &decimal(needed as f64 / GIB, 2),
            &decimal(available as f64 / GIB, 2),
        ],
    )
}

pub fn hint_downgrade(installed: &str, incoming: &str) -> String {
    tf(
        "BetterRecall {0} is already installed, which is newer than this installer ({1}). Use the newer installer, or uninstall BetterRecall first (your data is kept).",
        &[&installed, &incoming],
    )
}

pub fn unsupported_windows(min_build: u32, build: u32) -> String {
    tf(
        "BetterRecall needs Windows 10 version 2004 (build {0}) or later. This PC runs build {1}.",
        &[&min_build, &build],
    )
}

pub fn error_summary(err: &InstallError) -> String {
    match err {
        InstallError::InUse { path } => {
            tf("BetterRecall is still in use: {0}", &[&path.display()])
        }
        InstallError::Downgrade { installed, incoming } => tf(
            "installed version {0} is newer than {1} (pass /allowdowngrade to override)",
            &[installed, incoming],
        ),
        InstallError::Payload(reason) => {
            tf("installer payload is missing or damaged: {0}", &[reason])
        }
        InstallError::NotEnoughSpace { needed, available } => tf(
            "not enough disk space: need {0} bytes, only {1} bytes available",
            &[needed, available],
        ),
        InstallError::AlreadyRunning => {
            t("another BetterRecall installer is already running").to_string()
        }
        InstallError::Models(reason) => tf("model download failed: {0}", &[reason]),
        InstallError::DataLeft { error, .. } => error_summary(error),
        InstallError::Integrity(reason) => tf("integrity check failed: {0}", &[reason]),
        InstallError::Cancelled
        | InstallError::Other(_)
        | InstallError::Usage(_)
        | InstallError::UnsupportedWindows(_)
        | InstallError::Io { .. } => err.to_string(),
    }
}

pub fn step_label(step: Step) -> &'static str {
    match step {
        Step::Verifying => "Verifying the installer...",
        Step::Extracting => "Extracting files...",
        Step::Closing => "Closing BetterRecall...",
        Step::Swapping => "Moving files into place...",
        Step::Registering => "Registering BetterRecall...",
        Step::DownloadingModels => "Downloading models...",
        Step::StagingModels => "Downloading the new models. BetterRecall keeps running...",
        Step::RemovingModels => "Removing unused models...",
        Step::CheckingSpeed => "Measuring how fast this PC runs the AI models...",
        Step::SavingSettings => "Saving model selection...",
        Step::Unregistering => "Removing registration...",
        Step::RemovingFiles => "Removing installed files...",
        Step::DeletingData => "Deleting BetterRecall data...",
        Step::Done => "Finishing up...",
    }
}

pub fn update_failed_title() -> &'static str {
    t("Update failed")
}

pub fn update_not_started(version: &str) -> String {
    tf("BetterRecall {0} was installed, but it does not start and records nothing. Restart the PC or run Setup again.", &[&version])
}

pub fn update_put_back(new: &str, old: &str) -> String {
    tf("BetterRecall {0} did not start, so {1} was put back. It is recording again.", &[&new, &old])
}

pub fn update_put_back_off(new: &str, old: &str) -> String {
    tf("BetterRecall {0} did not start, so {1} was put back. Recording is off or paused, as before.", &[&new, &old])
}

pub fn update_put_back_not_running(new: &str, old: &str) -> String {
    tf(
        "BetterRecall {0} did not start, so {1} was put back. It does not start either and records nothing. Restart the PC or run Setup again.",
        &[&new, &old],
    )
}
