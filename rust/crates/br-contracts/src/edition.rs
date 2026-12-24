// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Lite/Full edition and the Windows build floor of each feature (plan 0.4.2 item 9).

use std::sync::OnceLock;

use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

pub const MIN_BUILD_LITE: u32 = 19041;
pub const MIN_BUILD_FULL: u32 = 22000;

pub const SETUP_EDITION_VALUE: &str = "SetupEdition";
pub const SETUP_MODEL_MODE_VALUE: &str = "ModelMode";
pub const SETUP_MODELS_LATER_VALUE: &str = "SetupModelsLater";

pub const EDITIONS: &[&str] = &["full", "lite"];

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(lp_version_information: *mut OSVERSIONINFOW) -> i32;
}

pub fn windows_build() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // SAFETY: info is a valid stack OSVERSIONINFOW with dwOSVersionInfoSize initialized to its exact size.
        if unsafe { RtlGetVersion(&mut info) } == 0 { info.dwBuildNumber } else { 0 }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Edition {
    Full,
    Lite,
}

impl Edition {
    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("lite") {
            Self::Lite
        } else {
            Self::Full
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Lite => "lite",
        }
    }

    pub fn product_name(self) -> &'static str {
        match self {
            Self::Full => "BetterRecall",
            Self::Lite => "BetterRecall Lite",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feature {
    ScreenCapture,
    BorderlessCapture,
    WindowsOcr,
    HelloForWindow,
    ExcludeOwnWindows,
    InstantReplay,
    Audio,
    ImageSearch,
    NsfwFilter,
    NameRedaction,
    ImageTools,
}

pub const ALL_FEATURES: &[Feature] = &[
    Feature::ScreenCapture,
    Feature::BorderlessCapture,
    Feature::WindowsOcr,
    Feature::HelloForWindow,
    Feature::ExcludeOwnWindows,
    Feature::InstantReplay,
    Feature::Audio,
    Feature::ImageSearch,
    Feature::NsfwFilter,
    Feature::NameRedaction,
    Feature::ImageTools,
];

impl Feature {
    pub fn min_build(self) -> u32 {
        match self {
            Self::ScreenCapture | Self::ExcludeOwnWindows | Self::InstantReplay | Self::Audio => {
                19041
            }
            Self::BorderlessCapture | Self::HelloForWindow => 22000,
            Self::WindowsOcr => 10240,
            Self::ImageSearch | Self::NsfwFilter | Self::NameRedaction | Self::ImageTools => 0,
        }
    }

    pub fn in_lite(self) -> bool {
        !matches!(
            self,
            Self::InstantReplay
                | Self::Audio
                | Self::ImageSearch
                | Self::NameRedaction
                | Self::ImageTools
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ScreenCapture => "Screen capture",
            Self::BorderlessCapture => "Capture without the yellow border",
            Self::WindowsOcr => "Windows OCR",
            Self::HelloForWindow => "Windows Hello for this window",
            Self::ExcludeOwnWindows => "Hiding BetterRecall from captures",
            Self::InstantReplay => "Instant replay",
            Self::Audio => "Audio transcription",
            Self::ImageSearch => "Search by picture content",
            Self::NsfwFilter => "Explicit content filter",
            Self::NameRedaction => "Name and address redaction",
            Self::ImageTools => "Screenshot tools for AI",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    On,
    NotInLite,
    OsTooOld { need: u32 },
}

impl Availability {
    pub fn is_on(self) -> bool {
        self == Self::On
    }

    pub fn reason(self) -> Option<String> {
        match self {
            Self::On => None,
            Self::NotInLite => Some("Not in BetterRecall Lite".to_string()),
            Self::OsTooOld { need } => Some(format!(
                "Needs Windows build {need} or later ({})",
                windows_name(need)
            )),
        }
    }
}

pub fn availability(feature: Feature, edition: Edition, build: u32) -> Availability {
    if edition == Edition::Lite && !feature.in_lite() {
        return Availability::NotInLite;
    }
    let need = feature.min_build();
    if build != 0 && build < need {
        return Availability::OsTooOld { need };
    }
    Availability::On
}

pub fn is_on(feature: Feature, edition: Edition, build: u32) -> bool {
    availability(feature, edition, build).is_on()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallChoice {
    Refuse,
    LiteOnly,
    Both,
}

pub fn install_choice(build: u32) -> InstallChoice {
    if build == 0 || build >= MIN_BUILD_FULL {
        InstallChoice::Both
    } else if build >= MIN_BUILD_LITE {
        InstallChoice::LiteOnly
    } else {
        InstallChoice::Refuse
    }
}

pub fn preselected_edition(build: u32, hardware_warns: bool) -> Edition {
    if hardware_warns || install_choice(build) != InstallChoice::Both {
        Edition::Lite
    } else {
        Edition::Full
    }
}

pub fn unavailable(edition: Edition, build: u32) -> Vec<(Feature, Availability)> {
    ALL_FEATURES
        .iter()
        .map(|&f| (f, availability(f, edition, build)))
        .filter(|(_, a)| !a.is_on())
        .collect()
}

pub fn tool_feature(tool: &str) -> Option<Feature> {
    match tool {
        "get_images" | "get_app_screenshot" | "capture_app_now" | "get_replay_frames" => {
            Some(Feature::ImageTools)
        }
        "list_replays" | "save_replay" => Some(Feature::InstantReplay),
        "get_transcript" => Some(Feature::Audio),
        _ => None,
    }
}

pub fn effective_settings(stored: &crate::settings::Settings, build: u32) -> crate::settings::Settings {
    let edition = Edition::parse(&stored.inference.edition);
    let on = |f: Feature| is_on(f, edition, build);
    let mut s = stored.clone();
    if !on(Feature::ScreenCapture) {
        s.capture.enabled = false;
    }
    if !on(Feature::InstantReplay) {
        s.replay.enabled = false;
    }
    if !on(Feature::Audio) {
        s.audio.system = false;
        s.audio.mic = false;
    }
    if !on(Feature::NsfwFilter) {
        s.privacy.nsfw_filter = false;
    }
    if !on(Feature::ImageSearch) {
        s.inference.embedding_model = "text".to_string();
    }
    if !on(Feature::NameRedaction) {
        s.privacy.redact_names = false;
        s.privacy.redact_addresses = false;
    }
    if !on(Feature::ExcludeOwnWindows) {
        s.security.exclude_own_windows = false;
    }
    if !on(Feature::ImageTools) {
        s.mcp.full_images = false;
        s.ai.full_images = false;
        if s.ai.share == crate::settings::AiShare::TEXT_IMAGES {
            s.ai.share = crate::settings::AiShare::TEXT.to_string();
        }
    }
    if !on(Feature::WindowsOcr) && s.ocr.engine == "windows" {
        s.ocr.engine = "onnx".to_string();
    }
    for def in crate::mcp_tools::MCP_TOOLS {
        if let Some(f) = tool_feature(def.name)
            && !on(f)
        {
            s.mcp.tools.insert(def.name.to_string(), false);
        }
    }
    s
}

pub fn windows_name(build: u32) -> &'static str {
    match build {
        b if b >= 26100 => "Windows 11 24H2",
        b if b >= 22631 => "Windows 11 23H2",
        b if b >= 22621 => "Windows 11 22H2",
        b if b >= 22000 => "Windows 11",
        b if b >= 19041 => "Windows 10 2004",
        b if b >= 18362 => "Windows 10 1903",
        b if b >= 17763 => "Windows 10 1809",
        _ => "Windows 10",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edition_parses_and_unknown_is_full() {
        let _why = br_testwhy::why!("documented: inference.edition accepts full or lite and unknown values default to full (agents.md 3.10)");
        assert_eq!(Edition::Lite, Edition::parse("lite"));
        assert_eq!(Edition::Lite, Edition::parse("LITE"));
        assert_eq!(Edition::Full, Edition::parse("full"));
        assert_eq!(Edition::Full, Edition::parse(""));
        assert_eq!(Edition::Full, Edition::parse("pro"));
        assert_eq!("lite", Edition::Lite.as_str());
    }

    #[test]
    fn lite_drops_exactly_the_heavy_features() {
        let _why = br_testwhy::why!("documented: Lite edition drops Replay, Audio, ImageSearch, NameRedaction and ImageTools while keeping OCR and NSFW (agents.md 3.5)");
        let off: Vec<Feature> = unavailable(Edition::Lite, 26100)
            .into_iter()
            .map(|(f, _)| f)
            .collect();
        assert_eq!(
            vec![
                Feature::InstantReplay,
                Feature::Audio,
                Feature::ImageSearch,
                Feature::NameRedaction,
                Feature::ImageTools
            ],
            off
        );
        assert!(unavailable(Edition::Full, 26100).is_empty());
        assert_eq!(
            Some("Not in BetterRecall Lite".to_string()),
            availability(Feature::Audio, Edition::Lite, 26100).reason()
        );
    }

    #[test]
    fn a_build_below_a_floor_turns_the_feature_off() {
        let _why = br_testwhy::why!("documented: Windows build floors 19041 and 22000 gate features on older OS builds (agents.md 3.5, 3.9)");
        assert_eq!(
            Availability::OsTooOld { need: 22000 },
            availability(Feature::BorderlessCapture, Edition::Full, 19045)
        );
        assert!(is_on(Feature::BorderlessCapture, Edition::Full, 22000));
        assert_eq!(
            Availability::OsTooOld { need: 19041 },
            availability(Feature::InstantReplay, Edition::Full, 18363)
        );
        assert!(is_on(Feature::ScreenCapture, Edition::Lite, 19041));
        assert!(!is_on(Feature::ScreenCapture, Edition::Lite, 18363));
        assert_eq!(
            Availability::NotInLite,
            availability(Feature::InstantReplay, Edition::Lite, 17763)
        );
        assert!(
            availability(Feature::HelloForWindow, Edition::Full, 19045)
                .reason()
                .unwrap()
                .contains("Windows 11")
        );
    }

    #[test]
    fn effective_settings_gate_lite_and_keep_the_stored_values() {
        let _why = br_testwhy::why!("documented: edition gating disables unavailable features in effective settings without mutating stored values (agents.md 3.2, 3.5)");
        let mut stored = crate::settings::Settings::default();
        stored.inference.edition = "lite".to_string();
        stored.audio.mic = true;
        stored.privacy.redact_names = true;
        stored.mcp.full_images = true;
        stored.mcp.tools.insert("get_images".to_string(), true);
        stored.mcp.tools.insert("search_history".to_string(), true);
        let e = effective_settings(&stored, 26100);
        assert!(!e.replay.enabled && !e.audio.mic && !e.audio.system);
        assert!(e.privacy.nsfw_filter && !e.privacy.redact_names);
        assert!(!e.mcp.full_images && !e.ai.full_images);
        assert_eq!("text", e.ai.share);
        assert_eq!(Some(&false), e.mcp.tools.get("get_images"));
        assert_eq!(Some(&false), e.mcp.tools.get("save_replay"));
        assert_eq!(Some(&true), e.mcp.tools.get("search_history"));
        assert!(e.capture.enabled && e.ocr.enabled, "Lite keeps snapshots and OCR");
        assert!(stored.audio.mic && stored.mcp.full_images && stored.replay.enabled);

        stored.inference.edition = "full".to_string();
        assert_eq!(stored, effective_settings(&stored, 26100));
        let old = effective_settings(&stored, 19045);
        assert!(old.replay.enabled, "replay works on 2004+");
        let ancient = effective_settings(&stored, 18363);
        assert!(!ancient.capture.enabled && !ancient.replay.enabled);
    }

    #[test]
    fn setup_floors_and_preselection() {
        let _why = br_testwhy::why!("documented: Setup refuses builds < 19041, allows Lite only on 19041..21999, and allows both on 22000+ (agents.md 3.9)");
        assert_eq!(InstallChoice::Refuse, install_choice(18363));
        assert_eq!(InstallChoice::LiteOnly, install_choice(19041));
        assert_eq!(InstallChoice::LiteOnly, install_choice(19045));
        assert_eq!(InstallChoice::Both, install_choice(22000));
        assert_eq!(Edition::Full, preselected_edition(26100, false));
        assert_eq!(Edition::Lite, preselected_edition(26100, true));
        assert_eq!(Edition::Lite, preselected_edition(19045, false));
    }
}
