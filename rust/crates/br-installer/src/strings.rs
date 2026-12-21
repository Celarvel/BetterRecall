// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Centralized English UI strings and catalog-backed model size labels for the installer wizard.

use std::path::Path;
use std::time::Duration;

use br_fetch::{Catalog, ModelSet};

use crate::hwcheck::{self, HwIssue};
use crate::install::ModelMode;
use crate::progress::Step;

pub const WINDOW_TITLE: &str = "BetterRecall Setup";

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

pub const SYSCHECK_EDITION_FULL: &str = "BetterRecall (full)";
pub const SYSCHECK_EDITION_FULL_DESC: &str =
    "Everything, including instant replay, sound and search by picture.";
pub const SYSCHECK_EDITION_LITE: &str = "BetterRecall Lite";
pub const SYSCHECK_EDITION_LITE_DESC: &str = "What Windows Recall does: screen snapshots, text search and security. Smaller download, for older or slower PCs.";
pub const SYSCHECK_FULL_NEEDS_WIN11: &str = "The full edition needs Windows 11 or later.";
pub const SYSCHECK_EDITION_KEPT: &str =
    "An upgrade keeps the installed edition. Change it in BetterRecall under Settings > Models.";

pub fn hw_issue_line(issue: &HwIssue) -> String {
    match issue {
        HwIssue::NoAccelerator => {
            "\u{2022} No Intel NPU and no dedicated graphics card. The AI would run on the CPU or the built-in graphics."
                .to_string()
        }
        HwIssue::WeakGpu { name, tflops } => format!(
            "\u{2022} {name}: about {tflops:.1} TFLOPS. BetterRecall needs about {:.1} TFLOPS or more.",
            hwcheck::WEAK_GPU_TFLOPS
        ),
        HwIssue::FewCores(n) => format!(
            "\u{2022} {n} CPU cores. {} or more are recommended.",
            hwcheck::MIN_CORES
        ),
        HwIssue::LowRam(mb) => format!(
            "\u{2022} {} GB of memory. {} GB or more are recommended.",
            (*mb as f64 / 1024.0).round() as u64,
            hwcheck::MIN_RAM_MB / 1024
        ),
    }
}

pub fn speed_weak_note(check: &crate::hwcheck::SpeedCheck) -> String {
    format!(
        "Measured on this PC: the AI would keep the {} about {:.0} % busy with the default settings \
         (BetterRecall aims for {:.0} % or less). Expect a performance impact while it records and searches.",
        check.device,
        check.share * 100.0,
        hwcheck::GPU_SHARE * 100.0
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

pub fn upgrade_versions(installed: &str, incoming: &str) -> String {
    format!("Installed version: {installed}\r\nNew version: {incoming}")
}

pub fn upgrade_download_summary(remaining: u64) -> String {
    if remaining == 0 {
        "Models to download: Nothing to download".to_string()
    } else {
        format!("Models to download: {}", format_approx_size(remaining))
    }
}

pub fn downgrade_refused(installed: &str, incoming: &str) -> String {
    format!(
        "BetterRecall {installed} is installed, which is newer than this Setup ({incoming}).\r\n\r\n\
         Use the newer installer, or uninstall BetterRecall first. Uninstalling keeps your data."
    )
}
pub const READY_INSTALL_LABEL: &str = "Install folder:";
pub const READY_DATA_LABEL: &str = "Data folder:";
pub const READY_MODELS_LABEL: &str = "Models folder:";
pub const READY_START_CHECK: &str = "Start BetterRecall when Setup finishes";

pub const UNINSTALL_HEADER: &str = "Uninstall BetterRecall";
pub const UNINSTALL_KEEP_MODELS: &str = "Delete my data, keep the downloaded models";
pub const UNINSTALL_DELETE: &str = "Delete everything";
pub const UNINSTALL_WARNING: &str = "This permanently deletes your screen history, replays, settings, keys and downloaded models. It cannot be undone.";
pub const UNINSTALL_WARNING_KEEP_MODELS: &str = "This permanently deletes your screen history, replays, settings and keys. It cannot be undone.";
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
    format!("about {:.1} GB", bytes as f64 / 1_000_000_000.0)
}

pub fn format_approx_size(bytes: u64) -> String {
    if bytes >= 100_000_000 {
        format_approx_gb(bytes)
    } else if bytes >= 100_000 {
        format!("about {:.1} MB", bytes as f64 / 1_000_000.0)
    } else {
        "under 1 MB".to_string()
    }
}

pub fn modify_removal_notice(component_ids: &[&str], total_bytes: u64) -> String {
    format!(
        "Next will remove: {} ({}).",
        component_ids.join(", "),
        format_approx_size(total_bytes)
    )
}

pub fn finish_uninstalled_models_kept(dir: &Path) -> String {
    format!("The downloaded models were kept in {}.", dir.display())
}

pub fn finish_uninstalled_kept_all(home: &Path, models: Option<&Path>) -> String {
    match models {
        Some(m) => format!(
            "Your data is still in {} and your models in {}.",
            home.display(),
            m.display()
        ),
        None => format!("Your data and models are still in {}.", home.display()),
    }
}

pub fn finish_uninstalled_data_kept(home: &Path) -> String {
    format!(
        "Some files were not created by BetterRecall, so {} was kept.",
        home.display()
    )
}

pub fn model_mode_radio_label(
    mode: ModelMode,
    catalog: Option<&Catalog>,
    planned: Option<&br_fetch::Selection>,
) -> String {
    let bytes = |c: &Catalog, set| crate::install::set_download_bytes(c, set, planned);
    match mode {
        ModelMode::Full => match catalog {
            Some(c) => format!("Full ({})", format_approx_gb(bytes(c, ModelSet::Full))),
            None => "Full".to_string(),
        },
        ModelMode::Minimal => match catalog {
            Some(c) => format!(
                "Minimal ({})",
                format_approx_gb(bytes(c, ModelSet::Minimal))
            ),
            None => "Minimal".to_string(),
        },
        ModelMode::Later => "Install models later".to_string(),
    }
}

pub fn lite_models_radio_label(
    catalog: Option<&Catalog>,
    planned: Option<&br_fetch::Selection>,
) -> String {
    match catalog {
        Some(c) => format!(
            "Lite models ({})",
            format_approx_size(crate::install::set_download_bytes(c, ModelSet::Lite, planned))
        ),
        None => "Lite models".to_string(),
    }
}

pub const LITE_MODELS_DESC: &str = "Text recognition (OCR) and text search: everything BetterRecall Lite needs.";

pub fn ready_lite_models_summary(
    mode: ModelMode,
    catalog: Option<&Catalog>,
    planned: Option<&br_fetch::Selection>,
) -> String {
    match (mode, catalog) {
        (ModelMode::Later, _) => ready_models_summary(ModelMode::Later, catalog, planned),
        (_, Some(c)) => format!(
            "Models to download: Lite ({})",
            format_approx_size(crate::install::set_download_bytes(c, ModelSet::Lite, planned))
        ),
        (_, None) => "Models to download: Lite".to_string(),
    }
}

pub fn model_mode_description(mode: ModelMode) -> &'static str {
    match mode {
        ModelMode::Full => {
            "Search, OCR, privacy filters and audio transcription. Every version is downloaded; the benchmark keeps the best one for this PC."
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
    let bytes = |c: &Catalog, set| crate::install::set_download_bytes(c, set, planned);
    match mode {
        ModelMode::Full => match catalog {
            Some(c) => format!(
                "Models to download: Full ({})",
                format_approx_gb(bytes(c, ModelSet::Full))
            ),
            None => "Models to download: Full".to_string(),
        },
        ModelMode::Minimal => match catalog {
            Some(c) => format!(
                "Models to download: Minimal ({})",
                format_approx_gb(bytes(c, ModelSet::Minimal))
            ),
            None => "Models to download: Minimal".to_string(),
        },
        ModelMode::Later => "Models to download: None (install later)".to_string(),
    }
}

pub fn format_download_progress(done: u64, total: u64, elapsed: Duration) -> String {
    let base = format!("{} / {}", format_size(done), format_size(total));
    let secs = elapsed.as_secs_f64();
    if done > 0 && secs >= 0.2 {
        let mb_per_sec = (done as f64 / 1_000_000.0) / secs;
        format!("{base} ({mb_per_sec:.1} MB/s)")
    } else {
        base
    }
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1_000_000_000.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    }
}

pub fn uninstall_keep_label(home: &Path) -> String {
    format!(
        "Keep my data and models (they stay in {} for a later install)",
        home.display()
    )
}

pub fn finish_installed(version: &str) -> String {
    format!("BetterRecall {version} is installed.")
}

pub fn finish_installed_as(product_name: &str, version: &str) -> String {
    format!("{product_name} {version} is installed.")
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
    let reason = short_failure_reason(reason);
    format!(
        "Model download did not finish ({reason}). BetterRecall is installed; run Setup again (Apps > Installed apps > Modify) or open Settings > Models in the app to try again."
    )
}

pub fn hint_not_enough_space(needed: u64, available: u64) -> String {
    const GIB: f64 = 1_073_741_824.0;
    format!(
        "Need {:.2} GB of free disk space, only {:.2} GB available.",
        needed as f64 / GIB,
        available as f64 / GIB
    )
}

pub fn hint_downgrade(installed: &str, incoming: &str) -> String {
    format!(
        "BetterRecall {installed} is already installed, which is newer than this installer ({incoming}). \
         Use the newer installer, or uninstall BetterRecall first (your data is kept)."
    )
}

pub fn step_label(step: Step) -> &'static str {
    match step {
        Step::Verifying => "Verifying the installer...",
        Step::Extracting => "Extracting files...",
        Step::Closing => "Closing BetterRecall...",
        Step::Swapping => "Moving files into place...",
        Step::Registering => "Registering BetterRecall...",
        Step::DownloadingModels => "Downloading models...",
        Step::RemovingModels => "Removing unused models...",
        Step::CheckingSpeed => "Measuring how fast this PC runs the AI models...",
        Step::SavingSettings => "Saving model selection...",
        Step::Unregistering => "Removing registration...",
        Step::RemovingFiles => "Removing installed files...",
        Step::DeletingData => "Deleting BetterRecall data...",
        Step::Done => "Finishing up...",
    }
}
