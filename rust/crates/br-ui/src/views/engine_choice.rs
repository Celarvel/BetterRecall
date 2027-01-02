// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! NSFW filter level and precision, embedding family and runtime choices (0.4.6 X1h, X3c).

use crate::i18n::{tr, trf};
use crate::views::settings_schema::SettingChoice;

pub const CHOICES_NSFW_LEVEL: &[SettingChoice] = &[
    SettingChoice { value: "off", label: "Off" },
    SettingChoice { value: "fast", label: "Fast: checked by the search model" },
    SettingChoice { value: "balanced", label: "Normal: with a second look" },
    SettingChoice { value: "strongest", label: "Strict: both models check every screen" },
];

pub const NSFW_FILTER_LABEL: &str = "Filter explicit images";
pub const NSFW_LEVEL_DESC: &str = "Explicit frames are deleted and never indexed. Normal and Strict need the image filter model.";
pub const NSFW_LEVEL_NO_HEAD: &str = "The search model cannot check images on this PC right now, so the image filter model checks them at every level.";
pub const NSFW_LEVEL_HARMLESS: &str = "Could filter out harmless pages.";
pub const NSFW_DOWNLOAD_TITLE: &str = "Download the image filter model?";
pub const NSFW_DOWNLOAD_TEXT: &str = "This setting needs the image filter model ({0}). The setting changes when the model is downloaded and checked. Until then, the current setting stays.";
pub const NSFW_DOWNLOAD_FAILED: &str = "The filter setting stays as it was.";
pub const NSFW_DOWNLOAD_SAVED: &str = "The image filter model is downloading. The filter setting changes when it is ready.";

pub const CHOICES_NSFW_PRECISION: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "fp32", label: "FP32" },
    SettingChoice { value: "fp16", label: "FP16" },
    SettingChoice { value: "int8", label: "INT8 (smallest, catches a little less)" },
];

pub const NSFW_TEXT_LABEL: &str = "Hide windows with explicit text";
pub const NSFW_TEXT_MISSING: &str = "The model for explicit text is not installed on this PC, so these windows are saved as they are.";
pub const NSFW_TEXT_DESC: &str = "A window with sexually explicit text is covered in black. Its text and title are not saved.";

pub const NSFW_THRESHOLD_LABEL: &str = "Limit for explicit images";
pub const NSFW_THRESHOLD_DESC: &str = "A lower value blocks more pictures, also harmless ones. 0.8 is the tested value.";

pub fn filter_model_asked(old: &br_contracts::Settings, new: &br_contracts::Settings) -> bool {
    use br_contracts::nsfw::{filter_model_wanted, filter_state, level_rank};
    let rank = |s: &br_contracts::Settings| level_rank(filter_state(&s.privacy));
    rank(new) > rank(old) && filter_model_wanted(new)
}

pub fn filter_model_to_fetch(list: &crate::mock::ModelsList) -> Option<i64> {
    list.components
        .iter()
        .find(|c| c.id == br_contracts::nsfw::FILTER_COMPONENT)
        .filter(|c| c.state != "complete")
        .map(|c| c.bytes)
}

pub fn nsfw_loaded_line(precision: Option<&str>) -> Option<String> {
    let p = precision?.trim();
    (!p.is_empty()).then(|| trf("Loaded: {0}", &[&p.to_ascii_uppercase()]))
}


pub const CHOICES_EMBEDDING_MODEL: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "betterrecall", label: "BetterRecall Embedding 1.2" },
    SettingChoice { value: "siglip2", label: "SigLIP 2" },
    SettingChoice { value: "text", label: "Text only" },
];

pub const CHOICES_EMBEDDING_PRECISION: &[SettingChoice] = &[
    SettingChoice { value: "auto", label: "Automatic" },
    SettingChoice { value: "fp16", label: "FP16" },
    SettingChoice { value: "int8", label: "INT8" },
];

pub fn embedding_space(family: &str) -> &'static str {
    if family == "siglip2" { "siglip2" } else { "betterrecall" }
}

pub fn switch_needs_reembed(from: &str, to: &str) -> bool {
    embedding_space(from) != embedding_space(to)
}

pub fn family_label(family: &str) -> &'static str {
    CHOICES_EMBEDDING_MODEL
        .iter()
        .find(|c| c.value == family)
        .map_or(tr("Automatic"), |c| tr(c.label))
}

pub fn reembed_confirm_text(family: &str, captures: Option<i64>, eta_secs: Option<i64>) -> String {
    let Some(captures) = captures else {
        return trf(
            "Switching to {0} indexes your whole history again. Search finds only re-indexed captures until it finishes.",
            &[&family_label(family)],
        );
    };
    let n = crate::mock::types::format_int_commas(captures);
    match eta_secs {
        Some(s) => trf(
            "Switching to {0} re-indexes {1} captures (about {2}). Search finds only re-indexed captures until it finishes.",
            &[&family_label(family), &n, &crate::views::reindex::format_eta(s)],
        ),
        None => trf(
            "Switching to {0} re-indexes {1} captures. Search finds only re-indexed captures until it finishes.",
            &[&family_label(family), &n],
        ),
    }
}

pub const REEMBED_CONFIRM_TITLE: &str = "Re-index your captures?";
pub const REEMBED_CONFIRM_OK: &str = "Switch and re-index";

pub fn runtime_pair_value(runtime: &str, device: &str) -> String {
    if runtime == "auto" {
        "auto".to_string()
    } else {
        format!("{runtime}:{}", device.to_ascii_lowercase())
    }
}

pub fn split_runtime_pair(value: &str) -> (String, Option<String>) {
    match value.split_once(':') {
        Some((rt, dev)) => (rt.to_string(), Some(dev.to_string())),
        None => (value.to_string(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_higher_level_waits_for_the_filter_model() {
        let _why = br_testwhy::why!("U6 review 4: Strictest to High with the model missing asked for a download and never changed the level");
        let at = |on: bool, level: &str| {
            let mut s = br_contracts::Settings::default();
            s.privacy.nsfw_filter = on;
            s.privacy.nsfw_level = level.to_string();
            s
        };
        assert!(filter_model_asked(&at(true, "fast"), &at(true, "balanced")));
        assert!(filter_model_asked(&at(false, "strongest"), &at(true, "balanced")));
        assert!(!filter_model_asked(&at(true, "strongest"), &at(true, "balanced")));
        assert!(!filter_model_asked(&at(true, "strongest"), &at(true, "fast")));
        assert!(!filter_model_asked(&at(false, "fast"), &at(true, "fast")));
    }

    #[test]
    fn nsfw_choices_match_the_contract() {
        let _why = br_testwhy::why!("documented: UI NSFW level/precision and embedding family choices must match br_contracts enums with Off as an extra first entry (D-59)");
        assert_eq!("off", CHOICES_NSFW_LEVEL[0].value);
        let levels: Vec<_> = CHOICES_NSFW_LEVEL[1..].iter().map(|c| c.value).collect();
        assert_eq!(br_contracts::nsfw::NSFW_LEVELS.to_vec(), levels);
        let precisions: Vec<_> = CHOICES_NSFW_PRECISION.iter().map(|c| c.value).collect();
        assert_eq!(br_contracts::nsfw::NSFW_PRECISIONS.to_vec(), precisions);
        let families: Vec<_> = CHOICES_EMBEDDING_MODEL.iter().map(|c| c.value).collect();
        assert_eq!(br_contracts::embedding_models::EMBEDDING_MODELS.to_vec(), families);
    }

    #[test]
    fn reembed_only_when_the_space_changes() {
        let _why = br_testwhy::why!("documented: switching between BetterRecall and text keeps the vector space, while switching to or from SigLIP 2 requires re-embedding (agents.md 3.10, 3.12)");
        assert!(switch_needs_reembed("betterrecall", "siglip2"));
        assert!(switch_needs_reembed("text", "siglip2"));
        assert!(switch_needs_reembed("siglip2", "auto"));
        assert!(!switch_needs_reembed("betterrecall", "text"));
        assert!(!switch_needs_reembed("auto", "betterrecall"));
        assert_eq!(
            "Switching to SigLIP 2 indexes 12,345 captures again (about 1 h 30 min). Until that is finished, search finds only the captures that are done.",
            reembed_confirm_text("siglip2", Some(12_345), Some(5_400))
        );
        assert!(!reembed_confirm_text("siglip2", Some(3), None).contains("about"));
        assert!(reembed_confirm_text("siglip2", None, None).contains("whole history"));
    }
}
