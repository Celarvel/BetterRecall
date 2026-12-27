// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! English texts the agent sends as they are, listed here so that they are in the catalogs and shown translated.

use crate::i18n::tr;

const AGENT_TEXTS: [&str; 17] = [
    "GitHub refused the request (rate limit). Try again later.",
    "No internet connection.",
    "This build cannot verify updates (it was built without the release key).",
    "This is an evaluation build, so updates are off. Install a release to get updates.",
    "No update release found.",
    "No newer update is available.",
    "Setup ended before the update was installed.",
    "Search",
    "Text search (BetterRecall Lite)",
    "Explicit-image filter",
    "On-screen text",
    "Redaction of names, addresses and other personal data",
    "NPU image search fallback",
    "Audio transcription",
    "Audio transcription (smaller, CPU-friendly)",
    "Audio transcription (smallest)",
    "Speech detection for transcription",
];

pub fn agent_text(raw: &str) -> &str {
    AGENT_TEXTS.iter().find(|t| **t == raw).map_or(raw, |t| tr(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_match_the_agent_h16() {
        let _why = br_testwhy::why!("s21 H16: model descriptions and update errors came from the agent in English and were shown untranslated; a text changed in the agent only would fall back to English again");
        let agent = concat!(
            include_str!("../../br-agent/src/host/update.rs"),
            include_str!("../../br-agent/src/host/models.rs")
        );
        for t in AGENT_TEXTS {
            assert!(agent.contains(&format!("\"{t}\"")), "{t}");
        }
        assert_eq!(agent_text("some other text"), "some other text");
    }
}
