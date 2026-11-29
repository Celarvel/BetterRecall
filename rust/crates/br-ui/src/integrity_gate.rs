// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Start-up install check (R9), as WinUI `Program.cs` did with `IntegrityCheck.EnforceOrExit`:
//! in a release build the UI verifies the signed manifest of the whole install folder before
//! anything else runs, and on failure logs to `integrity.log`, shows the "files were changed or
//! are damaged" box and exits 86. Dev and test builds (no embedded key) skip it.

use std::path::{Path, PathBuf};

use br_core::install_integrity::{ProgramKind, enforce_or_exit};

/// The install folder for a UI exe at `<install>\ui\BetterRecall.UI.exe`.
pub fn install_root(exe: &Path) -> PathBuf {
    exe.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(".."))
}

/// Runs the check for the running exe; returns only when it passes or is skipped.
pub fn enforce() {
    let root = std::env::current_exe()
        .map(|exe| install_root(&exe))
        .unwrap_or_else(|_| PathBuf::from(".."));
    enforce_or_exit(&root, ProgramKind::Gui);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_is_the_folder_above_ui() {
        let exe =
            Path::new(r"C:\Users\u\AppData\Local\Programs\BetterRecall\ui\BetterRecall.UI.exe");
        assert_eq!(
            install_root(exe),
            PathBuf::from(r"C:\Users\u\AppData\Local\Programs\BetterRecall")
        );
    }
}
