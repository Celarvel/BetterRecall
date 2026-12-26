// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Release notes for the "What's new" window: the last releases are built in, the installed one is
//! read from `RELEASE-NOTES.md` (bundled by `Scripts/release_layout.py`) when it is there.

use std::ops::Range;
use std::path::{Path, PathBuf};

use chrono::NaiveDate;

pub const RELEASE_NOTES_FILE: &str = "RELEASE-NOTES.md";
pub const MAX_NOTES_BYTES: usize = 256 * 1024;

fn candidates(ui_exe_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(2);
    if let Some(parent) = ui_exe_dir.parent() {
        out.push(parent.join(RELEASE_NOTES_FILE));
    }
    out.push(ui_exe_dir.join(RELEASE_NOTES_FILE));
    out
}

pub fn load_notes(ui_exe_dir: Option<&Path>) -> Option<String> {
    let dir = ui_exe_dir?;
    for path in candidates(dir) {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let cut = &bytes[..bytes.len().min(MAX_NOTES_BYTES)];
        let text = String::from_utf8_lossy(cut).into_owned();
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    None
}

const BANNER_070: Banner = Banner {
    dark: include_bytes!("../../assets/whats-new/0.7.0-dark.png"),
    light: include_bytes!("../../assets/whats-new/0.7.0-light.png"),
};

pub const RELEASES_BEFORE: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Banner {
    pub dark: &'static [u8],
    pub light: &'static [u8],
}

type BuiltIn = (&'static str, Option<(i32, u32, u32)>, &'static str, Option<Banner>);

const BUILT_IN: &[BuiltIn] = &[
    ("0.7.1-beta", None, include_str!("../../../../../docs/releases/v0.7.1-beta-release-notes.md"), None),
    ("0.7.0-beta", None, include_str!("../../../../../docs/releases/v0.7.0-beta-release-notes.md"), Some(BANNER_070)),
    ("0.6.1-beta", Some((2026, 12, 20)), include_str!("../../../../../docs/releases/v0.6.1-beta-release-notes.md"), None),
    ("0.6.0-beta", Some((2026, 12, 20)), include_str!("../../../../../docs/releases/v0.6.0-beta-release-notes.md"), None),
    ("0.5.3-beta", Some((2026, 12, 15)), include_str!("../../../../../docs/releases/v0.5.3-beta-release-notes.md"), None),
    ("0.5.2-beta", Some((2026, 12, 11)), include_str!("../../../../../docs/releases/v0.5.2-beta-release-notes.md"), None),
    ("0.5.1-beta", Some((2026, 12, 10)), include_str!("../../../../../docs/releases/v0.5.1-beta-release-notes.md"), None),
    ("0.5.0-beta", Some((2026, 12, 10)), include_str!("../../../../../docs/releases/v0.5.0-beta-release-notes.md"), None),
    ("0.4.5-beta.part3.hf2", Some((2026, 12, 6)), include_str!("../../../../../docs/releases/v0.4.5-beta.part3.hf2-release-notes.md"), None),
    ("0.4.5-beta.part3.hf1", Some((2026, 12, 6)), include_str!("../../../../../docs/releases/v0.4.5-beta.part3.hf1-release-notes.md"), None),
    ("0.4.5-beta.part3", Some((2026, 12, 6)), include_str!("../../../../../docs/releases/v0.4.5-beta.part3-release-notes.md"), None),
    ("0.4.5-beta.part2", Some((2026, 12, 4)), include_str!("../../../../../docs/releases/v0.4.5-beta.part2-release-notes.md"), None),
];

const HIGHLIGHTS: &str = "Highlights";
const FULL_TEXT: &str = "<details>";
const NOT_NEWS_FIRST_WORDS: &[&str] = &["reporting", "virustotal", "downloads", "not", "needs"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewsText {
    pub text: String,
    pub bold: Vec<Range<usize>>,
}

impl NewsText {
    fn push(&mut self, md: &str) {
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        for (i, part) in md.split("**").enumerate() {
            let from = self.text.len();
            self.text.push_str(&inline_text(part));
            if i % 2 == 1 && self.text.len() > from {
                self.bold.push(from..self.text.len());
            }
        }
    }

    fn of(md: &str) -> Self {
        let mut out = Self::default();
        out.push(md);
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewsGroup {
    pub name: String,
    pub items: Vec<NewsText>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub date: Option<NaiveDate>,
    pub banner: Option<Banner>,
    pub summary: NewsText,
    pub groups: Vec<NewsGroup>,
}

pub fn releases(ui_exe_dir: Option<&Path>, current: &str) -> Vec<Release> {
    let from = BUILT_IN.iter().position(|(v, ..)| *v == current).unwrap_or(0);
    BUILT_IN[from..]
        .iter()
        .take(RELEASES_BEFORE + 1)
        .map(|(version, date, built_in, banner)| {
            let installed = (*version == current).then(|| load_notes(ui_exe_dir)).flatten();
            let date = date.and_then(|(y, m, d)| NaiveDate::from_ymd_opt(y, m, d));
            Release { banner: *banner, ..release(version, date, installed.as_deref().unwrap_or(built_in)) }
        })
        .collect()
}

fn release(version: &str, date: Option<NaiveDate>, md: &str) -> Release {
    let mut out = Release {
        version: version.to_string(),
        date,
        banner: None,
        summary: NewsText::default(),
        groups: Vec::new(),
    };
    let mut news = true;
    let mut texts: Vec<Vec<NewsText>> = Vec::new();
    for line in md.lines().map(str::trim_end).take_while(|l| *l != FULL_TEXT) {
        if let Some(name) = line.strip_prefix("## ") {
            let name = inline_text(name.trim());
            news = !name.split(' ').next().is_some_and(|w| NOT_NEWS_FIRST_WORDS.contains(&w.to_lowercase().as_str()));
            if name == HIGHLIGHTS {
                continue;
            }
            if news {
                out.groups.push(NewsGroup { name, items: Vec::new() });
                texts.push(Vec::new());
            }
        } else if line.is_empty() || line.starts_with(['#', '|', ' ', '<']) || !news {
            continue;
        } else if let Some((group, text)) = out.groups.last_mut().zip(texts.last_mut()) {
            match line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
                Some(item) => group.items.push(NewsText::of(item.trim())),
                None => text.push(NewsText::of(line)),
            }
        } else {
            out.summary.push(line);
        }
    }
    for (group, text) in out.groups.iter_mut().zip(texts) {
        if group.items.is_empty() {
            group.items = text;
        }
    }
    out.groups.retain(|g| !g.items.is_empty());
    out
}

fn inline_text(s: &str) -> String {
    let s = s.replace("**", "").replace("__", "").replace('`', "");
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find("](") else {
            break;
        };
        let tail = &after[close + 2..];
        let Some(end) = tail.find(')') else {
            break;
        };
        out.push_str(&rest[..open]);
        let text = &after[..close];
        let url = &tail[..end];
        out.push_str(text);
        if !url.is_empty() && url != text {
            out.push_str(" (");
            out.push_str(url);
            out.push(')');
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_found_in_install_root_and_capped() {
        let _why = br_testwhy::why!("documented: in-app Changelog reads RELEASE-NOTES.md from the install root (parent of ui\\) and caps reads at 256 KiB (MAX_NOTES_BYTES) (agents.md 3.6, 3.12)");
        let root = std::env::temp_dir().join(format!("br-ui-release-notes-{}", std::process::id()));
        let ui = root.join("ui");
        std::fs::create_dir_all(&ui).unwrap();
        std::fs::write(root.join(RELEASE_NOTES_FILE), "x".repeat(MAX_NOTES_BYTES + 10)).unwrap();
        let text = load_notes(Some(&ui)).unwrap();
        assert_eq!(text.len(), MAX_NOTES_BYTES);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn built_in_list_starts_at_the_running_version_and_every_release_has_news() {
        let _why = br_testwhy::why!("0.8.0 What's new window: the list holds this release and the 10 before it; a version without an entry in BUILT_IN would show the newest older release as its own news");
        let current = env!("CARGO_PKG_VERSION");
        let all = releases(None, current);
        assert_eq!(all[0].version, current, "add this version and its release notes to BUILT_IN");
        assert_eq!(all.len(), RELEASES_BEFORE + 1);
        for r in &all {
            assert!(!r.summary.text.is_empty(), "{}: summary", r.version);
            assert!(!r.groups.is_empty(), "{}: groups", r.version);
            for g in &r.groups {
                assert!(!g.name.starts_with("Needs testing") && !g.name.starts_with("Downloads"), "{}: {}", r.version, g.name);
            }
        }
    }

    #[test]
    fn the_news_of_this_version_stay_short() {
        let _why = br_testwhy::why!("D-106: the 0.7.0 release notes had grown to ten groups, minutes of scrolling; the news are a short list, and everything after the fold line is left to the complete changelog");
        let r = &releases(None, env!("CARGO_PKG_VERSION"))[0];
        assert!(r.groups.len() <= 3, "{} groups", r.groups.len());
        assert!(r.groups.iter().all(|g| g.items.len() <= 6), "a group has more than 6 entries");
        let folded = release("1.0.0", None, "# T\n\nSum.\n\n## New\n\n- One\n\n<details>\n\n## More\n\n- Two\n");
        assert_eq!(1, folded.groups.len());
    }

    #[test]
    fn installed_notes_replace_the_built_in_text_of_the_running_version_only() {
        let _why = br_testwhy::why!("0.8.0 What's new window: a hotfix ships its own RELEASE-NOTES.md, which wins over the built-in text; the older releases keep theirs");
        let root = std::env::temp_dir().join(format!("br-ui-whats-new-{}", std::process::id()));
        let ui = root.join("ui");
        std::fs::create_dir_all(&ui).unwrap();
        let md = "# Installed\n\nFirst line\nsecond line\n\n## New\n\n- **One** `x`\n  - inner\n\n### Part\n\n- Two\n\n## Needs testing\n\n- Hidden\n";
        std::fs::write(root.join(RELEASE_NOTES_FILE), md).unwrap();
        let current = env!("CARGO_PKG_VERSION");
        let all = releases(Some(&ui), current);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(all[0].summary.text, "First line second line");
        assert_eq!(all[0].groups.len(), 1);
        let items: Vec<&str> = all[0].groups[0].items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(items, ["One x", "Two"]);
        assert_eq!(all[0].groups[0].items[0].bold.first(), Some(&(0..3)));
        assert_eq!(all[1..], releases(None, current)[1..]);
    }
}
