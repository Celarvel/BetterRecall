// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The release notes and the banner that ship with the app, and the short text made from the notes. Nothing here is
//! downloaded.

use std::path::Path;

pub const NOTES_FILE: &str = "RELEASE-NOTES.md";
pub const BANNER_FILE: &str = "WHATS-NEW.png";
pub const MAX_NOTES_BYTES: usize = 256 * 1024;
pub const MAX_BANNER_BYTES: u64 = 4 * 1024 * 1024;
pub const CHANGELOG_URL: &str = "https://celarvel.com/BetterRecall/Changelogs/";
pub const FULL_TEXT: &str = "<details>";
pub const PER_GROUP: usize = 6;
pub const MAX_SHORT_CHARS: usize = 1_800;
const NOT_NEWS_FIRST_WORDS: &[&str] = &["reporting", "virustotal", "downloads", "not", "needs"];

pub fn read_notes(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_NOTES_BYTES)]).into_owned();
    (!text.trim().is_empty()).then_some(text)
}

pub fn heading_name(heading: &str) -> &str {
    heading.trim_start_matches(|c: char| !c.is_alphanumeric()).trim_end()
}

pub fn is_news(name: &str) -> bool {
    !name.split(' ').next().is_some_and(|w| NOT_NEWS_FIRST_WORDS.contains(&w.to_lowercase().as_str()))
}

pub fn is_text_line(line: &str) -> bool {
    !line.is_empty() && !line.starts_with(['#', '|', ' ', '<', '!'])
}

pub fn short_text(md: &str) -> String {
    let mut groups: Vec<(String, Vec<&str>, usize)> = Vec::new();
    let mut news = false;
    for line in md.lines().map(str::trim_end).take_while(|l| *l != FULL_TEXT) {
        if let Some(h) = line.strip_prefix("## ") {
            news = is_news(heading_name(h));
            if news {
                groups.push((format!("**{}**", h.trim()), Vec::new(), 0));
            }
        } else if news
            && is_text_line(line)
            && let Some((_, lines, more)) = groups.last_mut()
        {
            if lines.len() < PER_GROUP {
                lines.push(line);
            } else {
                *more += 1;
            }
        }
    }
    let mut out = String::new();
    let mut used = 0;
    for (heading, lines, more) in groups.iter().filter(|g| !g.1.is_empty()) {
        let more = (*more > 0).then(|| format!("- … {more} more"));
        let mut head = if out.is_empty() { format!("{heading}\n") } else { format!("\n{heading}\n") };
        for line in lines.iter().copied().chain(more.as_deref()) {
            let add = format!("{head}{line}\n");
            let len = add.chars().count();
            if used + len > MAX_SHORT_CHARS {
                out.push('…');
                return out;
            }
            out.push_str(&add);
            used += len;
            head.clear();
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_short_text_fits_a_chat_message_and_keeps_only_the_news() {
        let _why = br_testwhy::why!("0.8.0 update trigger, verified 2026-12-28: Discord cuts a message after 2,000 characters and the full notes have 40,000; the short text stops at <details>, leaves out VirusTotal and testing notes, and ends at a whole line");
        let md = "# BetterRecall 9\n\n<picture>\n</picture>\n\n## \u{2b50} Highlights\n\nBig **news**.\n\n## New\n\n- a\n- b\n- c\n- d\n- e\n- f\n- g\n- h\n\n## VirusTotal\n\n- link\n\n<details>\n\n## Fixes\n\n- all\n";
        assert_eq!(short_text(md), "**\u{2b50} Highlights**\nBig **news**.\n\n**New**\n- a\n- b\n- c\n- d\n- e\n- f\n- \u{2026} 2 more");
        let long = format!("## New\n\n{}", format!("- {}\n", "x".repeat(700)).repeat(5));
        let got = short_text(&long);
        assert!(got.chars().count() <= MAX_SHORT_CHARS + 1 && got.ends_with("x\n\u{2026}"), "{}", got.len());
        for version in ["0.7.0", "0.7.1", "0.8.0"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../../docs/releases/v{version}-beta-release-notes.md"));
            let got = short_text(&read_notes(&path).unwrap());
            assert!(got.contains("Highlights") && !got.contains('<') && got.chars().count() <= MAX_SHORT_CHARS + 1, "{version}: {got}");
        }
    }
}
