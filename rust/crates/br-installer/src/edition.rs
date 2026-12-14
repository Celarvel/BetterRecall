// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Lite/Full edition choice in Setup (plan 0.4.2 item 9): the Windows build, which edition a run
//! installs, and which model set goes with it.

use std::fs;
use std::mem::size_of;

use br_contracts::edition::{InstallChoice, MIN_BUILD_FULL, MIN_BUILD_LITE, install_choice};
use br_contracts::{DataPaths, Edition, strip_jsonc};
use br_fetch::ModelSet;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

use crate::InstallError;
use crate::ctx::Ctx;
use crate::install::ModelMode;
use crate::registry;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(lp_version_information: *mut OSVERSIONINFOW) -> i32;
}

pub fn windows_build() -> u32 {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: info is a valid stack OSVERSIONINFOW with dwOSVersionInfoSize initialized to its byte size.
    if unsafe { RtlGetVersion(&mut info) } != 0 {
        return 0;
    }
    info.dwBuildNumber
}

pub fn effective_build(dev_override: Option<u32>) -> u32 {
    dev_override.unwrap_or_else(windows_build)
}

pub fn unsupported_windows_message(build: u32) -> String {
    format!(
        "BetterRecall needs Windows 10 version 2004 (build {MIN_BUILD_LITE}) or later. This PC runs build {build}."
    )
}

pub fn full_needs_windows_11_message(build: u32) -> String {
    format!(
        "The full edition needs Windows 11 (build {MIN_BUILD_FULL}) or later. This PC runs build {build}; install BetterRecall Lite instead (/edition=lite)."
    )
}

pub fn resolve_edition(
    build: u32,
    cli: Option<Edition>,
    fresh_install: bool,
    hardware_warns: bool,
) -> Result<Option<Edition>, InstallError> {
    let choice = install_choice(build);
    if choice == InstallChoice::Refuse {
        return Err(InstallError::UnsupportedWindows(
            unsupported_windows_message(build),
        ));
    }
    if cli == Some(Edition::Full) && choice == InstallChoice::LiteOnly {
        return Err(InstallError::UnsupportedWindows(
            full_needs_windows_11_message(build),
        ));
    }
    if let Some(e) = cli {
        return Ok(Some(e));
    }
    if fresh_install {
        return Ok(Some(br_contracts::edition::preselected_edition(
            build,
            hardware_warns,
        )));
    }
    Ok(None)
}

pub fn installed_edition(ctx: &Ctx) -> Edition {
    if let Some(e) = registry::read_setup_edition(ctx) {
        return e;
    }
    fs::read_to_string(DataPaths::settings_file(&ctx.home))
        .ok()
        .and_then(|raw| edition_from_settings(&raw))
        .unwrap_or(Edition::Full)
}

pub fn kept_data_edition(ctx: &Ctx) -> Option<Edition> {
    fs::read_to_string(DataPaths::settings_file(&ctx.home))
        .ok()
        .and_then(|raw| edition_from_settings(&raw))
}

pub fn edition_from_settings(raw: &str) -> Option<Edition> {
    let value: serde_json::Value = serde_json::from_str(&strip_jsonc(raw)).ok()?;
    value
        .get("inference")?
        .get("edition")?
        .as_str()
        .map(Edition::parse)
}

pub fn model_set_for(mode: ModelMode, edition: Edition) -> Option<ModelSet> {
    match (mode, edition) {
        (ModelMode::Later, _) => None,
        (_, Edition::Lite) => Some(ModelSet::Lite),
        (m, Edition::Full) => m.to_model_set(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edition_resolution() {
        let _why = br_testwhy::why!("documented: Lite needs build >=19041, Full needs >=22000, fresh weak PCs preselect Lite, upgrades keep prior edition (agents.md 3.9)");
        for cli in [None, Some(Edition::Lite), Some(Edition::Full)] {
            let err = resolve_edition(18363, cli, true, false).unwrap_err();
            assert!(matches!(err, InstallError::UnsupportedWindows(_)));
            assert!(err.to_string().contains("18363"));
        }
        let err = resolve_edition(19045, Some(Edition::Full), true, false).unwrap_err();
        assert!(err.to_string().contains("Windows 11"), "{err}");
        assert_eq!(
            Some(Edition::Lite),
            resolve_edition(19045, Some(Edition::Lite), true, false).unwrap()
        );
        assert_eq!(
            Some(Edition::Full),
            resolve_edition(26100, None, true, false).unwrap()
        );
        assert_eq!(
            Some(Edition::Lite),
            resolve_edition(26100, None, true, true).unwrap()
        );
        assert_eq!(
            Some(Edition::Lite),
            resolve_edition(19041, None, true, false).unwrap()
        );
        assert_eq!(None, resolve_edition(26100, None, false, true).unwrap());
        assert_eq!(None, resolve_edition(19045, None, false, false).unwrap());
        assert_eq!(
            Some(Edition::Full),
            resolve_edition(26100, Some(Edition::Full), false, true).unwrap()
        );
        assert_eq!(
            Some(Edition::Full),
            resolve_edition(0, Some(Edition::Full), true, false).unwrap()
        );
    }

    #[test]
    fn lite_takes_the_lite_model_set() {
        let _why = br_testwhy::why!("documented: Lite edition downloads ModelSet::Lite for Full/Minimal modes and None for Later (agents.md 3.9)");
        assert_eq!(
            Some(ModelSet::Lite),
            model_set_for(ModelMode::Full, Edition::Lite)
        );
        assert_eq!(
            Some(ModelSet::Lite),
            model_set_for(ModelMode::Minimal, Edition::Lite)
        );
        assert_eq!(None, model_set_for(ModelMode::Later, Edition::Lite));
        assert_eq!(
            Some(ModelSet::Full),
            model_set_for(ModelMode::Full, Edition::Full)
        );
        assert_eq!(
            Some(ModelSet::Minimal),
            model_set_for(ModelMode::Minimal, Edition::Full)
        );
        assert_eq!(None, model_set_for(ModelMode::Later, Edition::Full));
    }

    #[test]
    fn edition_read_from_settings_leniently() {
        let _why = br_testwhy::why!("2dd8e86 (M17): reinstall over kept data re-picked edition and risked deleting Full models; read inference.edition leniently from JSONC settings.json");
        assert_eq!(
            Some(Edition::Lite),
            edition_from_settings(r#"{ "inference": { "edition": "lite" } }"#)
        );
        assert_eq!(
            Some(Edition::Full),
            edition_from_settings(
                "// c\n{\"inference\":{\"edition\":\"full\",\"imageTokens\":\"x\"}}"
            )
        );
        assert_eq!(None, edition_from_settings(r#"{ "inference": {} }"#));
        assert_eq!(None, edition_from_settings("not json"));
    }
}
