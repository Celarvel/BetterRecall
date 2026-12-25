// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The user guide: the pages of `docs/wiki`, their index, the search over them and the "Learn more" links.

use std::rc::Rc;
use std::sync::LazyLock;

use gpui::{AnyElement, App, Global, IntoElement as _, ParentElement as _, SharedString, Styled as _, Window, div, px};
use gpui_component::h_flex;

use crate::fluent::controls::FluentHyperlinkButton;
use crate::i18n::tr;
use crate::views::settings_schema::{self, SettingsRoute};

const SOURCES: &[(&str, &str, Option<&str>)] = include!(concat!(env!("OUT_DIR"), "/wiki_pages.rs"));

#[derive(Debug, Clone)]
pub struct WikiSection {
    pub heading: String,
    pub anchor: String,
    pub body: SharedString,
    folded: String,
}

#[derive(Debug, Clone)]
pub struct WikiPage {
    pub id: &'static str,
    pub title: &'static str,
    pub group: &'static str,
    pub summary: &'static str,
    pub order: u32,
    pub pages: Vec<&'static str>,
    pub settings: Vec<&'static str>,
    pub keys: Vec<&'static str>,
    pub related: Vec<&'static str>,
    pub sections: Vec<WikiSection>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiHit {
    pub page: &'static str,
    pub section: usize,
    pub title: String,
    pub text: String,
    score: u32,
}

static PAGES: LazyLock<Vec<WikiPage>> = LazyLock::new(|| {
    let mut pages: Vec<WikiPage> = SOURCES.iter().map(|(id, text, body)| parse(id, text, *body)).collect();
    pages.sort_by_key(|p| p.order);
    pages
});

pub fn pages() -> &'static [WikiPage] {
    &PAGES
}

pub fn page(id: &str) -> Option<&'static WikiPage> {
    pages().iter().find(|p| p.id == id)
}

pub fn page_of_nav(nav: &str) -> Option<&'static WikiPage> {
    pages().iter().find(|p| p.pages.contains(&nav))
}

pub fn page_of_settings(sub: &str) -> Option<&'static WikiPage> {
    pages().iter().find(|p| p.settings.contains(&sub))
}

fn page_of_key(key: &str) -> Option<&'static WikiPage> {
    pages().iter().find(|p| p.keys.contains(&key))
}

pub fn target(link: &str) -> Option<(&'static WikiPage, usize)> {
    let (file, anchor) = link.split_once('#').unwrap_or((link, ""));
    let page = page(file.strip_suffix(".md").unwrap_or(file))?;
    let section = page.sections.iter().position(|s| !anchor.is_empty() && s.anchor == anchor).unwrap_or(0);
    Some((page, section))
}

fn parse(id: &'static str, text: &'static str, body: Option<&'static str>) -> WikiPage {
    let mut lines = text.lines();
    lines.next();
    let mut page = WikiPage {
        id,
        title: id,
        group: "",
        summary: "",
        order: u32::MAX,
        pages: Vec::new(),
        settings: Vec::new(),
        keys: Vec::new(),
        related: Vec::new(),
        sections: Vec::new(),
    };
    let list = |v: &'static str| v.split(',').map(str::trim).filter(|v| !v.is_empty()).collect::<Vec<_>>();
    for line in lines.by_ref().take_while(|l| *l != "---") {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "title" => page.title = value,
            "group" => page.group = value,
            "summary" => page.summary = value,
            "order" => page.order = value.parse().unwrap_or(u32::MAX),
            "pages" => page.pages = list(value),
            "settings" => page.settings = list(value),
            "keys" => page.keys = list(value),
            "related" => page.related = list(value),
            _ => {}
        }
    }
    page.sections = match body {
        Some(body) => sections(body.lines()),
        None => sections(lines),
    };
    page
}

fn sections<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<WikiSection> {
    let mut out: Vec<(String, String)> = vec![(String::new(), String::new())];
    let mut fenced = false;
    for line in lines {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        match line.strip_prefix("## ") {
            Some(heading) if !fenced => out.push((heading.trim().to_string(), String::new())),
            _ if !fenced && line.starts_with("# ") => {}
            _ => {
                if let Some((_, body)) = out.last_mut() {
                    body.push_str(line);
                    body.push('\n');
                }
            }
        }
    }
    out.into_iter()
        .enumerate()
        .filter(|(i, (_, body))| *i == 0 || !body.trim().is_empty())
        .map(|(_, (heading, body))| WikiSection {
            anchor: anchor(&heading),
            folded: plain(&body).to_lowercase(),
            body: SharedString::from(body.trim().to_string()),
            heading,
        })
        .collect()
}

fn anchor(heading: &str) -> String {
    heading
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

fn plain(markdown: &str) -> String {
    let markdown = markdown.lines().map(|l| l.strip_prefix("- ").unwrap_or(l)).collect::<Vec<_>>().join("\n");
    let mut out = String::with_capacity(markdown.len());
    let mut rest = markdown.as_str();
    while let Some(i) = rest.find("](") {
        out.push_str(&rest[..i]);
        rest = &rest[i + 2..];
        rest = rest.find(')').map_or("", |j| &rest[j + 1..]);
    }
    out.push_str(rest);
    out.replace(['*', '`', '|', '['], "").split_whitespace().collect::<Vec<_>>().join(" ")
}

fn snippet(body: &str, word: &str) -> String {
    const BEFORE: usize = 50;
    const LENGTH: usize = 160;
    let text: Vec<char> = plain(body).chars().collect();
    let lower: String = text.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let at = lower.find(word).map_or(0, |b| lower[..b].chars().count());
    let mut from = at.saturating_sub(BEFORE);
    while from > 0 && text[from - 1] != ' ' {
        from -= 1;
    }
    let mut to = (from + LENGTH).min(text.len());
    while to < text.len() && text[to] != ' ' {
        to += 1;
    }
    let mut out = String::new();
    if from > 0 {
        out.push('\u{2026}');
    }
    out.extend(&text[from..to]);
    if to < text.len() {
        out.push('\u{2026}');
    }
    out
}

pub fn search(query: &str, max: usize) -> Vec<WikiHit> {
    let query = query.trim().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<WikiHit> = Vec::new();
    for page in pages() {
        let title = page.title.to_lowercase();
        let summary = page.summary.to_lowercase();
        let key = page.keys.iter().any(|k| k.to_lowercase() == query);
        for (i, section) in page.sections.iter().enumerate() {
            let heading = section.heading.to_lowercase();
            let mut score = 0;
            for word in &words {
                let mut found = section.folded.matches(word).take(3).count() as u32;
                if heading.contains(word) {
                    found += 12;
                }
                if i == 0 && title.contains(word) {
                    found += 30;
                }
                if i == 0 && summary.contains(word) {
                    found += 8;
                }
                if found == 0 {
                    score = 0;
                    break;
                }
                score += found;
            }
            if words.len() > 1 && section.folded.contains(&query) {
                score += 20;
            }
            if i == 0 && key {
                score += 40;
            }
            if score > 0 {
                hits.push(WikiHit {
                    page: page.id,
                    section: i,
                    title: if section.heading.is_empty() {
                        page.title.to_string()
                    } else {
                        format!("{} > {}", page.title, section.heading)
                    },
                    text: if section.body.is_empty() {
                        page.summary.to_string()
                    } else {
                        snippet(&section.body, words[0])
                    },
                    score,
                });
            }
        }
    }
    for hit in settings_schema::search_settings(&query, settings_schema::SEARCH_MAX) {
        let found = match hit.route {
            SettingsRoute::Setting { key, .. } => page_of_key(key),
            SettingsRoute::Sub(sub) => page_of_settings(sub),
            SettingsRoute::Category(_) => None,
        };
        if let Some(page) = found.filter(|p| !hits.iter().any(|h| h.page == p.id)) {
            hits.push(WikiHit {
                page: page.id,
                section: 0,
                title: page.title.to_string(),
                text: hit.label,
                score: u32::from(hit.score),
            });
        }
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    hits.truncate(max);
    hits
}

type OpenPage = Rc<dyn Fn(&str, &mut Window, &mut App)>;

pub struct WikiOpener(pub OpenPage);

impl Global for WikiOpener {}

pub fn learn_more(button: &'static str, page: Option<&'static WikiPage>, cx: &App) -> Option<AnyElement> {
    let id = page?.id;
    let open = cx.try_global::<WikiOpener>()?.0.clone();
    Some(
        FluentHyperlinkButton::new(button, tr("Learn more"))
            .on_click(move |_, window, cx| open(id, window, cx))
            .into_any_element(),
    )
}

pub fn titled(title: gpui::Div, nav: &'static str, cx: &App) -> gpui::Div {
    h_flex()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .items_start()
        .justify_between()
        .gap(px(12.0))
        .child(div().min_w_0().child(title))
        .children(learn_more("page-learn-more", page_of_nav(nav), cx))
}

#[cfg(test)]
mod tests {
    #[test]
    fn code_comments_are_no_headings_f3() {
        let _why = br_testwhy::why!("documented: a comment in a code block of a guide page starts no section, so the page keeps its text and a link finds its heading (0.8.0 F3)");
        let text = "Intro\n\n## The panic key\n\n```\n## not a heading\n# 1. Check\n```\n";
        let got = super::sections(text.lines());
        assert_eq!(vec!["", "the-panic-key"], got.iter().map(|s| s.anchor.as_str()).collect::<Vec<_>>());
        assert!(got[1].body.contains("## not a heading") && got[1].body.contains("# 1. Check"));
        let (page, section) = super::target("shortcuts.md#the-panic-key").expect("the guide has the page");
        assert_eq!("The panic key", page.sections[section].heading);
    }
}
