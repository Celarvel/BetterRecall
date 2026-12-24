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
        "notifications.show.replaySaved" | "notifications.show.replayFailed" => Feature::InstantReplay,
        "notifications.show.fallbackWhisper" => Feature::Audio,
        k if k.starts_with("audio.") => Feature::Audio,
        "privacy.nsfwLevel" | "privacy.nsfwThreshold" => Feature::ImageSearch,
        k if k.starts_with("privacy.nsfw") => Feature::NsfwFilter,
        "privacy.redactNames" | "privacy.redactAddresses" => Feature::NameRedaction,
        "inference.imageTokens" | "inference.embeddingModel" => Feature::ImageSearch,
        "ai.fullImages" | "mcp.fullImages" => Feature::ImageTools,
        "security.excludeOwnWindows" => Feature::ExcludeOwnWindows,
        k if k.starts_with("capture.") && k != "capture.consented" => Feature::ScreenCapture,
        _ => return None,
    })
}

pub fn fixed_value(key: &str, s: &Settings) -> Option<&'static str> {
    (key == "privacy.nsfwLevel" && !is_on(Feature::ImageSearch, s)).then_some("balanced")
}

fn usable(key: &str, s: &Settings) -> bool {
    key_feature(key).is_none_or(|f| is_on(f, s))
}

pub fn shown_on(key: &str, on: bool, s: &Settings) -> bool {
    on && (key == "replay.encryptExports" || usable(key, s))
}

pub fn shown_warning(key: &str, warning: Option<&'static str>, s: &Settings) -> Option<&'static str> {
    warning.filter(|_| usable(key, s))
}

pub fn panic_text(s: &Settings) -> &'static str {
    if is_on(Feature::InstantReplay, s) {
        tr("Clears the replay buffer, queues and preview cache from memory and flushes the database log. If panic purge minutes is set, it also deletes that many recent minutes.")
    } else {
        tr("Clears queues and the preview cache from memory and flushes the database log. If panic purge minutes is set, it also deletes that many recent minutes.")
    }
}

pub fn shortcut_text(spec: &crate::views::settings_schema::ShortcutSpec, s: &Settings) -> &'static str {
    if spec.action == "panic" && !is_on(Feature::InstantReplay, s) {
        tr("Clear the queues from memory at once.")
    } else {
        tr(spec.description)
    }
}

pub fn category_text(id: &str, description: &'static str, s: &Settings) -> &'static str {
    if id == "shortcuts" && !is_on(Feature::InstantReplay, s) {
        tr("Search, pause and panic shortcuts")
    } else {
        tr(description)
    }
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

pub fn shows_bench_link(group: &str, s: &Settings) -> bool {
    group == "inference" || (group == "replay" && edition(s) == Edition::Full)
}

pub fn audio_models_reason(key: &str, s: &Settings, models_missing: bool) -> Option<String> {
    let audio_key = key == "audio.system" || key == "audio.mic";
    (audio_key && models_missing && hears(s) && !s.get_bool(key).unwrap_or(false))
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
    fn the_replay_page_of_lite_has_no_benchmark_link() {
        let _why = br_testwhy::why!("0.8.0 Lite sandbox: the Instant replay page of Lite offered 'Open benchmark' above rows that Lite does not have; the benchmark gives no replay advice there (L5)");
        let mut s = Settings::default();
        assert!(shows_bench_link("inference", &s) && shows_bench_link("replay", &s) && !shows_bench_link("audio", &s));
        s.inference.edition = "lite".to_string();
        assert!(shows_bench_link("inference", &s) && !shows_bench_link("replay", &s));
    }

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
    fn lite_audio_page_names_no_speech_models_f14() {
        let _why = br_testwhy::why!("F14: the audio rows in Lite said they need the speech models; audio_models_reason is empty where the edition has no audio");
        let mut s = Settings::default();
        s.inference.edition = "lite".to_string();
        assert_eq!(None, audio_models_reason("audio.system", &s, true));
        assert_eq!(None, audio_models_reason("audio.mic", &s, true));
    }

    #[test]
    fn lite_filter_strength_is_balanced_and_fixed_f13() {
        let _why = br_testwhy::why!("F13: Lite showed Strongest and an active search-vector sensitivity, both without effect; fixed_value shows balanced and only the image filter settings stay active");
        use crate::views::settings_schema::find_descriptor;
        let enabled = |key: &str, s: &Settings| find_descriptor(key).unwrap().is_enabled(s);
        for level in ["fast", "strongest"] {
            let mut s = Settings::default();
            s.privacy.nsfw_filter = true;
            s.privacy.nsfw_level = level.to_string();
            assert_eq!(None, fixed_value("privacy.nsfwLevel", &s));
            assert!(enabled("privacy.nsfwLevel", &s) && enabled("privacy.nsfwThreshold", &s));
            s.inference.edition = "lite".to_string();
            assert_eq!(Some("balanced"), fixed_value("privacy.nsfwLevel", &s));
            assert!(!enabled("privacy.nsfwLevel", &s) && !enabled("privacy.nsfwThreshold", &s));
            assert!(enabled("privacy.nsfwPrecision", &s), "{level}");
            s.privacy.nsfw_filter = false;
            assert!(!enabled("privacy.nsfwPrecision", &s), "{level}");
        }
    }

    #[test]
    fn lite_greys_notifications_it_never_sends_u6() {
        let _why = br_testwhy::why!("U6: Lite offered the switches for replay and speech notifications that it never sends");
        let mut s = Settings::default();
        for key in ["notifications.show.replaySaved", "notifications.show.replayFailed", "notifications.show.fallbackWhisper"] {
            s.inference.edition = "full".to_string();
            assert_eq!(None, key_reason(key, &s), "{key}");
            s.inference.edition = "lite".to_string();
            assert!(key_reason(key, &s).is_some(), "{key}");
        }
        assert_eq!(None, key_reason("notifications.show.fallbackDevice", &s));
    }

    #[test]
    fn lite_texts_name_no_replay_f15() {
        let _why = br_testwhy::why!("F15: the Danger zone, the panic shortcut and the Shortcuts category named the replay buffer in Lite, which has none");
        use crate::views::settings_schema::{SHORTCUT_SPECS, SUB_CATEGORIES};
        let panic = SHORTCUT_SPECS.iter().find(|x| x.action == "panic").unwrap();
        let cat = SUB_CATEGORIES.iter().find(|x| x.id == "shortcuts").unwrap();
        let mut s = Settings::default();
        for lite in [false, true] {
            s.inference.edition = if lite { "lite" } else { "full" }.to_string();
            for text in [panic_text(&s), shortcut_text(panic, &s), category_text(cat.id, cat.description, &s)] {
                assert_eq!(!lite, text.contains("replay"), "{text}");
            }
        }
    }

    #[test]
    fn audio_switch_that_is_on_stays_enabled() {
        let _why = br_testwhy::why!("documented: an already-enabled audio switch stays interactive when speech models are missing so the user can turn it off (agents.md 3.12)");
        let mut s = Settings::default();
        s.audio.mic = true;
        assert_eq!(None, audio_models_reason("audio.mic", &s, true));
    }

    #[test]
    fn encrypt_replays_shows_its_value_and_no_warning_in_lite_f15() {
        let _why = br_testwhy::why!("F15: in Lite the greyed 'Encrypt saved replays' said Off with a warning about plain MP4 files although the setting was on; it shows the saved value, and settings that are not usable show no warning");
        let mut s = Settings::default();
        let warn = Some("plain MP4");
        assert_eq!(warn, shown_warning("replay.encryptExports", warn, &s));
        s.inference.edition = "lite".to_string();
        assert_eq!(None, shown_warning("replay.encryptExports", warn, &s));
        assert_eq!(warn, shown_warning("security.requireUnlock", warn, &s));
        assert!(shown_on("replay.encryptExports", true, &s));
        assert!(!shown_on("replay.encryptExports", false, &s));
        assert!(!shown_on("replay.audio", true, &s));
        assert!(shown_on("capture.enabled", true, &s));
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
