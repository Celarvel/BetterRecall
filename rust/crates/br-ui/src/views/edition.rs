// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! BetterRecall Lite and Windows build floors in the UI (plan 0.4.2 item 9): which settings,
//! groups and pages are greyed or hidden, and why.

use std::sync::atomic::{AtomicU32, Ordering};

use br_contracts::edition::{Availability, Edition, Feature, availability};

use crate::i18n::{tr, trf};
use crate::mock::Settings;

/// `--mock-build <n>`: pretend to run on that Windows build (screenshots of the red banners).
static BUILD_OVERRIDE: AtomicU32 = AtomicU32::new(0);

pub fn set_build_override(build: u32) {
    BUILD_OVERRIDE.store(build, Ordering::Relaxed);
}

/// The Windows build the floors are checked against (0 = unknown, passes every floor).
pub fn build() -> u32 {
    match BUILD_OVERRIDE.load(Ordering::Relaxed) {
        0 => br_core::win32::windows_build(),
        b => b,
    }
}

pub fn edition(s: &Settings) -> Edition {
    Edition::parse(&s.inference.edition)
}

pub fn feature(f: Feature, s: &Settings) -> Availability {
    availability(f, edition(s), build())
}

pub fn is_on(f: Feature, s: &Settings) -> bool {
    feature(f, s).is_on()
}

/// The feature a setting belongs to, for settings the edition or OS can turn off.
pub fn key_feature(key: &str) -> Option<Feature> {
    Some(match key {
        k if k.starts_with("replay.") => Feature::InstantReplay,
        k if k.starts_with("audio.") => Feature::Audio,
        k if k.starts_with("privacy.nsfw") => Feature::NsfwFilter,
        "privacy.redactNames" | "privacy.redactAddresses" => Feature::NameRedaction,
        "inference.imageTokens" | "inference.embeddingModel" => Feature::ImageSearch,
        "ai.fullImages" | "mcp.fullImages" => Feature::ImageTools,
        "security.excludeOwnWindows" => Feature::ExcludeOwnWindows,
        k if k.starts_with("capture.") && k != "capture.consented" => Feature::ScreenCapture,
        _ => return None,
    })
}

/// The feature a whole Settings group belongs to (banner at the top of the group).
pub fn group_feature(group: &str) -> Option<Feature> {
    match group {
        "replay" => Some(Feature::InstantReplay),
        "audio" => Some(Feature::Audio),
        "capture" => Some(Feature::ScreenCapture),
        "nsfw" => Some(Feature::NsfwFilter),
        _ => None,
    }
}

/// Why a setting is greyed, or `None` when the edition and OS allow it.
pub fn key_reason(key: &str, s: &Settings) -> Option<String> {
    key_feature(key).and_then(|f| reason_text(feature(f, s)))
}

/// 0.4.6 A4 (F7): greys an audio switch that is off while the speech models are missing. A switch
/// that is on stays enabled so it can be turned off.
pub fn audio_models_reason(key: &str, s: &Settings, models_missing: bool) -> Option<String> {
    let audio_key = key == "audio.system" || key == "audio.mic";
    (audio_key && models_missing && !s.get_bool(key).unwrap_or(false))
        .then(|| tr("Needs the speech models").to_string())
}

/// `Availability::reason` with the Lite text translated (the OS-floor text comes from br-contracts).
fn reason_text(a: Availability) -> Option<String> {
    match a {
        Availability::NotInLite => Some(tr("Not in BetterRecall Lite").to_string()),
        _ => a.reason(),
    }
}

/// Banner text for a group the edition or OS turns off: (red?, title, message).
pub fn group_banner(group: &str, s: &Settings) -> Option<(bool, String, String)> {
    let f = group_feature(group)?;
    match feature(f, s) {
        Availability::On => None,
        Availability::NotInLite => Some((
            false,
            tr("Not in BetterRecall Lite").to_string(),
            trf(
                "{0} is part of the full edition. Switch to it on the Models page; your history and settings stay.",
                &[&tr(f.label())],
            ),
        )),
        a @ Availability::OsTooOld { .. } => Some((
            true,
            trf("{0} doesn't work on this Windows version", &[&tr(f.label())]),
            a.reason().unwrap_or_default(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_switch_is_greyed_with_reason_when_models_missing() {
        let s = Settings::default();
        assert_eq!(
            Some("Needs the speech models".to_string()),
            audio_models_reason("audio.system", &s, true)
        );
        assert_eq!(
            Some("Needs the speech models".to_string()),
            audio_models_reason("audio.mic", &s, true)
        );
        assert_eq!(None, audio_models_reason("audio.system", &s, false));
        assert_eq!(None, audio_models_reason("audio.language", &s, true));
    }

    #[test]
    fn audio_switch_that_is_on_stays_enabled() {
        let mut s = Settings::default();
        s.audio.mic = true;
        assert_eq!(None, audio_models_reason("audio.mic", &s, true));
    }

    #[test]
    fn lite_greys_the_full_only_settings_and_keeps_the_rest() {
        let mut s = Settings::default();
        s.inference.edition = "lite".to_string();
        assert_eq!(
            Some("Not in BetterRecall Lite".to_string()),
            key_reason("replay.seconds", &s)
        );
        assert!(key_reason("audio.mic", &s).is_some());
        assert!(key_reason("privacy.nsfwFilter", &s).is_none());
        assert!(key_reason("privacy.redactNames", &s).is_some());
        assert!(key_reason("mcp.fullImages", &s).is_some());
        assert!(key_reason("privacy.redactCards", &s).is_none());
        assert!(key_reason("ocr.engine", &s).is_none());
        assert!(key_reason("capture.intervalMs", &s).is_none());
        let (red, title, _) = group_banner("replay", &s).unwrap();
        assert!(!red && title.contains("Lite"));
        assert!(group_banner("nsfw", &s).is_none());
        assert!(group_banner("security", &s).is_none());
        s.inference.edition = "full".to_string();
        assert!(key_reason("replay.seconds", &s).is_none());
    }
}
