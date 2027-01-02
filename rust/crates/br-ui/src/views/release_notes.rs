// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Release notes for the "What's new" window: the last releases are built in, the installed one is
//! read from `RELEASE-NOTES.md` (bundled by `Scripts/release_layout.py`) when it is there. The emoji of a
//! heading are for the release page; the window draws its own icons.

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

type BuiltIn = (&'static str, Option<&'static str>, &'static str, Option<Banner>);

const BUILT_IN: &[BuiltIn] = &[
    ("0.7.2-beta", None, include_str!("../../../../../docs/releases/v0.7.2-beta-release-notes.md"), None),
    ("0.7.1-beta", Some("2026-12-28T02:58:58Z"), include_str!("../../../../../docs/releases/v0.7.1-beta-release-notes.md"), None),
    ("0.7.0-beta", Some("2026-12-27T05:59:12Z"), include_str!("../../../../../docs/releases/v0.7.0-beta-release-notes.md"), Some(BANNER_070)),
    ("0.6.1-beta", Some("2026-12-20T07:49:54Z"), include_str!("../../../../../docs/releases/v0.6.1-beta-release-notes.md"), None),
    ("0.6.0-beta", Some("2026-12-19T23:49:16Z"), include_str!("../../../../../docs/releases/v0.6.0-beta-release-notes.md"), None),
    ("0.5.3-beta", Some("2026-12-15T06:23:32Z"), include_str!("../../../../../docs/releases/v0.5.3-beta-release-notes.md"), None),
    ("0.5.2-beta", Some("2026-12-11T14:00:22Z"), include_str!("../../../../../docs/releases/v0.5.2-beta-release-notes.md"), None),
    ("0.5.1-beta", Some("2026-12-10T15:57:55Z"), include_str!("../../../../../docs/releases/v0.5.1-beta-release-notes.md"), None),
    ("0.5.0-beta", Some("2026-12-10T14:29:41Z"), include_str!("../../../../../docs/releases/v0.5.0-beta-release-notes.md"), None),
    ("0.4.5-beta.part3.hf2", Some("2026-12-06T07:00:31Z"), include_str!("../../../../../docs/releases/v0.4.5-beta.part3.hf2-release-notes.md"), None),
    ("0.4.5-beta.part3.hf1", Some("2026-12-06T04:36:02Z"), include_str!("../../../../../docs/releases/v0.4.5-beta.part3.hf1-release-notes.md"), None),
    ("0.4.5-beta.part3", Some("2026-12-06T02:04:09Z"), include_str!("../../../../../docs/releases/v0.4.5-beta.part3-release-notes.md"), None),
    ("0.4.5-beta.part2", Some("2026-12-04T16:55:18Z"), include_str!("../../../../../docs/releases/v0.4.5-beta.part2-release-notes.md"), None),
];

const HIGHLIGHTS: &str = "Highlights";
const FULL_TEXT: &str = "<details>";
const NOT_NEWS_FIRST_WORDS: &[&str] = &["reporting", "virustotal", "downloads", "not", "needs"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewsText {
    pub text: String,
    pub bold: Vec<Range<usize>>,
    pub links: Vec<(Range<usize>, String)>,
}

impl NewsText {
    fn push(&mut self, md: &str) {
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        for (i, part) in md.split("**").enumerate() {
            let from = self.text.len();
            self.push_inline(part);
            if i % 2 == 1 && self.text.len() > from {
                self.bold.push(from..self.text.len());
            }
        }
    }

    fn push_inline(&mut self, md: &str) {
        let md = md.replace("__", "").replace('`', "");
        let mut rest = md.as_str();
        while let Some(at) = [rest.find('['), rest.find("https://")].into_iter().flatten().min() {
            self.text.push_str(&rest[..at]);
            rest = &rest[at..];
            let from = self.text.len();
            if rest.starts_with('[') {
                let link = rest[1..].split_once("](").and_then(|(text, tail)| Some((text, tail.split_once(')')?)));
                let Some((text, (url, after))) = link.filter(|(text, _)| !text.contains('[')) else {
                    self.text.push('[');
                    rest = &rest[1..];
                    continue;
                };
                self.text.push_str(text);
                if let Some(url) = link_target(url) {
                    self.links.push((from..self.text.len(), url));
                }
                rest = after;
            } else {
                let end = rest.find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '>' | ',')).unwrap_or(rest.len());
                let url = rest[..end].trim_end_matches(['.', ';', ':']);
                self.text.push_str(url);
                self.links.push((from..self.text.len(), url.to_string()));
                rest = &rest[url.len()..];
            }
        }
        self.text.push_str(rest);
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
            let date = date.and_then(|t| local_date(t, &chrono::Local));
            Release { banner: *banner, ..release(version, date, installed.as_deref().unwrap_or(built_in)) }
        })
        .collect()
}

fn local_date<Tz: chrono::TimeZone>(released_utc: &str, zone: &Tz) -> Option<NaiveDate> {
    chrono::DateTime::parse_from_rfc3339(released_utc).ok().map(|t| t.with_timezone(zone).date_naive())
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
            let name = inline_text(name.trim_start_matches(|c: char| !c.is_alphanumeric()).trim_end());
            news = !name.split(' ').next().is_some_and(|w| NOT_NEWS_FIRST_WORDS.contains(&w.to_lowercase().as_str()));
            if name == HIGHLIGHTS {
                continue;
            }
            if news {
                out.groups.push(NewsGroup { name, items: Vec::new() });
                texts.push(Vec::new());
            }
        } else if line.is_empty() || line.starts_with(['#', '|', ' ', '<', '!']) || !news {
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

const RELEASE_FILES: &str = "https://github.com/Celarvel/BetterRecall/blob/main/docs/releases/";

fn link_target(url: &str) -> Option<String> {
    if url.starts_with("https://") {
        return Some(url.to_string());
    }
    let own_file = url.ends_with(".md") && !url.contains([':', '/', '\\', '%']) && !url.contains("..");
    own_file.then(|| format!("{RELEASE_FILES}{url}"))
}

fn inline_text(s: &str) -> String {
    let mut out = NewsText::default();
    out.push_inline(&s.replace("**", ""));
    out.text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_of_the_release_page_headings_stay_out_of_the_window() {
        let _why = br_testwhy::why!("0.7.1: the release page and the window share one short text, with emoji on its headings; in the window they would hide the section icons and turn Highlights into a list of its own");
        let r = release("1.0.0", None, "## \u{2B50} Highlights\n\nSum.\n\n## \u{1F39A}\u{FE0F} Changed\n\n- One\n\n## \u{26A0}\u{FE0F} Needs testing\n\n- Two\n");
        assert_eq!("Sum.", r.summary.text);
        assert_eq!(vec!["Changed"], r.groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>());
        for r in releases(None, env!("CARGO_PKG_VERSION")) {
            assert!(r.groups.iter().all(|g| g.name != HIGHLIGHTS && g.name.starts_with(char::is_alphanumeric)), "{}", r.version);
        }
    }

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

    #[test]
    fn the_release_day_follows_the_time_zone() {
        let _why = br_testwhy::why!("0.7.1: the release dates were fixed days, so they were wrong in other time zones; 0.6.0-beta came out on 19 December in London and on 20 December in Hanoi");
        let day = |hours: i32| local_date("2026-12-19T23:49:16Z", &chrono::FixedOffset::east_opt(hours * 3600).unwrap()).unwrap().to_string();
        assert_eq!(("2026-12-19".to_string(), "2026-12-20".to_string()), (day(0), day(7)));
        assert!(BUILT_IN.iter().all(|(v, t, ..)| t.is_none_or(|t| local_date(t, &chrono::Utc).is_some()) || panic!("{v}: bad release time")));
    }

    #[test]
    fn pictures_stay_on_github_and_only_safe_links_open() {
        let _why = br_testwhy::why!("D-106: the banner picture of the GitHub page showed up as raw text in the What's new window; pictures are left out there, and of the links only https and our own notes files open");
        for r in releases(None, env!("CARGO_PKG_VERSION")) {
            let texts = std::iter::once(&r.summary).chain(r.groups.iter().flat_map(|g| &g.items));
            for text in texts {
                assert!(!text.text.contains("docs/images") && !text.text.contains("<img"), "{}: {}", r.version, text.text);
                assert!(text.links.iter().all(|(_, url)| url.starts_with("https://")), "{}", r.version);
            }
        }
        let t = NewsText::of("**See** [the list](CHANGELOG-0.7.0-beta.md), https://celarvel.com. [no](javascript:x) [no](../x.md)");
        assert_eq!(t.text, "See the list, https://celarvel.com. no no");
        let links: Vec<_> = t.links.iter().map(|(r, url)| (&t.text[r.clone()], url.as_str())).collect();
        let list = format!("{RELEASE_FILES}CHANGELOG-0.7.0-beta.md");
        assert_eq!(links, [("the list", list.as_str()), ("https://celarvel.com", "https://celarvel.com")]);
    }
}
