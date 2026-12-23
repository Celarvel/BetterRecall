// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! BetterRecall Lite and Windows build floors in the UI (plan 0.4.2 item 9): which settings,
//! groups and pages are greyed or hidden, and why.

use std::sync::atomic::{AtomicU32, Ordering};

use br_contracts::edition::{Availability, Edition, Feature, availability};

use crate::i18n::{tr, trf};
use crate::mock::Settings;

static BUILD_OVERRIDE: AtomicU32 = AtomicU32::new(0);

pub fn set_build_override(build: u32) {
    BUILD_OVERRIDE.store(build, Ordering::Relaxed);
}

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

pub fn hears(s: &Settings) -> bool {
    is_on(Feature::Audio, s)
}

pub fn search_hint(s: &Settings) -> &'static str {
    if hears(s) {
        tr("Search everything you have seen or heard")
    } else {
        tr("Search everything you have seen")
    }
}

pub fn ask_hint(s: &Settings) -> &'static str {
    if hears(s) {
        tr("Ask about anything you saw or heard...")
    } else {
        tr("Ask about anything you saw...")
    }
}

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

pub fn group_feature(group: &str) -> Option<Feature> {
    match group {
        "replay" => Some(Feature::InstantReplay),
        "audio" => Some(Feature::Audio),
        "capture" => Some(Feature::ScreenCapture),
        "nsfw" => Some(Feature::NsfwFilter),
        _ => None,
    }
}

pub fn key_reason(key: &str, s: &Settings) -> Option<String> {
    key_feature(key).and_then(|f| reason_text(feature(f, s)))
}

pub fn audio_models_reason(key: &str, s: &Settings, models_missing: bool) -> Option<String> {
    let audio_key = key == "audio.system" || key == "audio.mic";
    (audio_key && models_missing && !s.get_bool(key).unwrap_or(false))
        .then(|| tr("Needs the speech models").to_string())
}

fn reason_text(a: Availability) -> Option<String> {
    match a {
        Availability::NotInLite => Some(tr("Not in BetterRecall Lite").to_string()),
        _ => a.reason(),
    }
}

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
        let _why = br_testwhy::why!("documented: audio.system and audio.mic switches are disabled with a reason when speech models are missing (743fc5d, agents.md 3.10, 3.12)");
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
    fn hints_name_sound_only_where_it_is_recorded_f4() {
        let _why = br_testwhy::why!("0.7.0 sandbox F4: search and AI Ask in Lite offered what you heard, but Lite records no sound");
        let mut s = Settings::default();
        assert!(search_hint(&s).contains("heard") && ask_hint(&s).contains("heard"));
        s.inference.edition = "lite".to_string();
        assert!(!search_hint(&s).contains("heard") && !ask_hint(&s).contains("heard"));
    }

    #[test]
    fn audio_switch_that_is_on_stays_enabled() {
        let _why = br_testwhy::why!("documented: an already-enabled audio switch stays interactive when speech models are missing so the user can turn it off (agents.md 3.12)");
        let mut s = Settings::default();
        s.audio.mic = true;
        assert_eq!(None, audio_models_reason("audio.mic", &s, true));
    }

    #[test]
    fn lite_greys_the_full_only_settings_and_keeps_the_rest() {
        let _why = br_testwhy::why!("cde796e: Lite edition greys replay, audio, NER, and fullImages settings while keeping privacy.nsfwFilter, card redaction, and OCR enabled (agents.md 3.10, 3.12)");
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
