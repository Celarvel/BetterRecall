// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Start-up install check (R9), as WinUI `Program.cs` did with `IntegrityCheck.EnforceOrExit`:
//! in a release build the UI verifies the signed manifest of the whole install folder before
//! anything else runs, and on failure logs to `integrity.log`, shows the "files were changed or

use std::path::{Path, PathBuf};

use br_core::install_integrity::{ProgramKind, enforce_or_exit};

pub fn install_root(exe: &Path) -> PathBuf {
    exe.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(".."))
}

pub fn enforce() {
    let root = std::env::current_exe()
        .map(|exe| install_root(&exe))
        .unwrap_or_else(|_| PathBuf::from(".."));
    // PRIVACY: verifies the signed install manifest before UI startup and exits on tampering.
    enforce_or_exit(&root, ProgramKind::Gui);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_is_the_folder_above_ui() {
        let _why = br_testwhy::why!("F1 (8d46ade): PRIVACY startup integrity check (integrity_gate.rs) must resolve install root as parent of ui\\ to verify integrity.json (agents.md 3.12)");
        let exe =
            Path::new(r"C:\Users\u\AppData\Local\Programs\BetterRecall\ui\BetterRecall.UI.exe");
        assert_eq!(
            install_root(exe),
            PathBuf::from(r"C:\Users\u\AppData\Local\Programs\BetterRecall")
        );
    }
}
