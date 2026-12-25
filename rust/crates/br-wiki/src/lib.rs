// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The user guide: the pages of `docs/wiki` built in, their index, the way between them and the search over them.

pub mod ai;
pub mod ascii;
pub mod markdown;

use std::sync::LazyLock;

use markdown::{Block, Node};

const SOURCES: &[(&str, &str, Option<&str>)] = include!(concat!(env!("OUT_DIR"), "/wiki_pages.rs"));

static TRANSLATED: &[(&str, &str, &str)] = include!(concat!(env!("OUT_DIR"), "/wiki_translated.rs"));

static SHORT: &[(&str, &str, Option<&str>)] = include!(concat!(env!("OUT_DIR"), "/wiki_short.rs"));

#[derive(Debug, Clone)]
pub struct WikiSection {
    pub level: u8,
    pub heading: String,
    pub anchor: String,
    pub body: String,
    folded: String,
}

impl WikiSection {
    pub fn blocks(&self) -> Vec<Block> {
        markdown::blocks(&self.body)
    }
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

#[derive(Debug, Clone)]
pub struct WikiGroup {
    pub name: &'static str,
    pub pages: Vec<&'static WikiPage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiHit {
    pub page: &'static str,
    pub section: usize,
    pub title: String,
    pub text: String,
    pub score: u32,
}

static PAGES: LazyLock<Vec<WikiPage>> = LazyLock::new(|| {
    let mut pages: Vec<WikiPage> = SOURCES.iter().map(|(id, text, body)| parse(id, text, *body)).collect();
    pages.sort_by_key(|p| p.order);
    pages
});

static LOCAL: LazyLock<Vec<(&'static str, WikiPage)>> = LazyLock::new(|| {
    TRANSLATED.iter().filter_map(|(lang, id, text)| Some((*lang, translate(page(id)?, text)?))).collect()
});

static GROUPS: LazyLock<Vec<WikiGroup>> = LazyLock::new(|| {
    let mut out: Vec<WikiGroup> = Vec::new();
    for page in pages() {
        match out.iter_mut().find(|g| g.name == page.group) {
            Some(group) => group.pages.push(page),
            None => out.push(WikiGroup { name: page.group, pages: vec![page] }),
        }
    }
    out
});

pub fn pages() -> &'static [WikiPage] {
    &PAGES
}

pub fn groups() -> &'static [WikiGroup] {
    &GROUPS
}

pub fn page(id: &str) -> Option<&'static WikiPage> {
    pages().iter().find(|p| p.id == id)
}

pub fn page_in(id: &str, lang: &str) -> Option<&'static WikiPage> {
    LOCAL.iter().find(|(l, p)| *l == lang && p.id == id).map(|(_, p)| p).or_else(|| page(id))
}

fn translate(english: &WikiPage, text: &'static str) -> Option<WikiPage> {
    let local = parse(english.id, text, None);
    let levels = |p: &WikiPage| p.sections.iter().map(|s| s.level).collect::<Vec<_>>();
    if levels(&local) != levels(english) {
        return None;
    }
    let mut out = english.clone();
    if local.title != english.id {
        out.title = local.title;
    }
    if !local.summary.is_empty() {
        out.summary = local.summary;
    }
    for (to, from) in out.sections.iter_mut().zip(local.sections) {
        *to = WikiSection { anchor: std::mem::take(&mut to.anchor), ..from };
    }
    Some(out)
}

pub fn page_of_nav(nav: &str) -> Option<&'static WikiPage> {
    pages().iter().find(|p| p.pages.contains(&nav))
}

pub fn page_of_settings(sub: &str) -> Option<&'static WikiPage> {
    pages().iter().find(|p| p.settings.contains(&sub))
}

pub fn page_of_key(key: &str) -> Option<&'static WikiPage> {
    pages().iter().find(|p| p.keys.contains(&key))
}

pub fn short_text(id: &str) -> Option<(&'static str, &'static str)> {
    let (_, text, source) = *SHORT.iter().find(|(page, ..)| *page == id)?;
    let Some(rest) = text.strip_prefix("---").and_then(|t| t.strip_prefix("\r\n").or_else(|| t.strip_prefix('\n'))) else {
        return Some(("", text));
    };
    let end = rest.find("\n---").unwrap_or(rest.len());
    let body = source.unwrap_or_else(|| rest.get(end + 4..).unwrap_or(""));
    Some((rest[..end].trim_end(), body.trim_start_matches(['\r', '\n'])))
}

pub fn target(link: &str) -> Option<(&'static WikiPage, usize)> {
    let (file, anchor) = link.split_once('#').unwrap_or((link, ""));
    let page = page(file.strip_suffix(".md").unwrap_or(file))?;
    let section = page.sections.iter().position(|s| !anchor.is_empty() && s.anchor == anchor).unwrap_or(0);
    Some((page, section))
}

pub fn find_page(name: &str) -> Option<&'static WikiPage> {
    let id = anchor(name.trim().strip_suffix(".md").unwrap_or(name.trim()));
    page(&id).or_else(|| pages().iter().find(|p| anchor(p.title) == id))
}

pub fn suggest(name: &str, max: usize) -> Vec<&'static WikiPage> {
    let name = anchor(name.trim());
    let near = name.chars().count().div_ceil(2).min(3);
    let mut out: Vec<(usize, &'static WikiPage)> = pages()
        .iter()
        .filter_map(|p| {
            let title = anchor(p.title);
            let inside = name.len() > 2 && (p.id.contains(&name) || title.contains(&name) || name.contains(p.id));
            let away = distance(&name, p.id).min(distance(&name, &title));
            (inside || away <= near).then_some((if inside { 0 } else { away }, p))
        })
        .collect();
    out.sort_by_key(|(away, _)| *away);
    let mut out: Vec<&'static WikiPage> = out.into_iter().map(|(_, p)| p).collect();
    if out.is_empty() {
        for hit in search(&name.replace('-', " "), max * 3) {
            if let Some(p) = page(hit.page).filter(|p| !out.iter().any(|o| o.id == p.id)) {
                out.push(p);
            }
        }
    }
    out.truncate(max);
    out
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let cost = corner + usize::from(x != *y);
            corner = row[j + 1];
            row[j + 1] = cost.min(corner + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

impl WikiPage {
    pub fn section(&self, name: &str) -> Option<usize> {
        let name = anchor(name.trim().trim_start_matches('#').trim());
        if name.is_empty() {
            return None;
        }
        let at = |f: &dyn Fn(&str) -> bool| self.sections.iter().position(|s| !s.anchor.is_empty() && f(&s.anchor));
        at(&|a| a == name).or_else(|| at(&|a| a.starts_with(&name))).or_else(|| at(&|a| a.contains(&name)))
    }

    pub fn section_end(&self, section: usize) -> usize {
        let level = self.sections[section].level;
        let deeper = self.sections[section + 1..].iter().take_while(|s| section > 0 && s.level > level).count();
        section + 1 + deeper
    }

    pub fn previous(&self) -> Option<&'static WikiPage> {
        let at = pages().iter().position(|p| p.id == self.id)?;
        pages().get(at.checked_sub(1)?)
    }

    pub fn next(&self) -> Option<&'static WikiPage> {
        let at = pages().iter().position(|p| p.id == self.id)?;
        pages().get(at + 1)
    }

    pub fn related_pages(&self) -> Vec<&'static WikiPage> {
        self.related.iter().filter_map(|id| page(id)).collect()
    }
}

fn parse(id: &'static str, text: &'static str, body: Option<&'static str>) -> WikiPage {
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
    let mut lines = text.lines();
    lines.next();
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
    let lines: Vec<&str> = body.map_or_else(|| lines.collect(), |b| b.lines().collect());
    page.sections = sections(&lines);
    page
}

fn sections(lines: &[&str]) -> Vec<WikiSection> {
    let nodes = markdown::parse(&lines.join("\n"));
    let mut starts: Vec<(u8, String, usize)> = vec![(1, String::new(), 0)];
    let mut ends: Vec<usize> = Vec::new();
    for Node { block, lines } in &nodes {
        match block {
            Block::Heading { level: 1, .. } if starts.len() == 1 => starts[0].2 = lines.end,
            Block::Heading { level: level @ 2..=3, text } => {
                ends.push(lines.start);
                starts.push((*level, markdown::text(text), lines.end));
            }
            _ => {}
        }
    }
    ends.push(lines.len());
    let mut out: Vec<WikiSection> = Vec::new();
    for (i, ((level, heading, from), to)) in starts.iter().zip(&ends).enumerate() {
        let body = lines[*from..*to].join("\n").trim().to_string();
        let parent = starts.get(i + 1).is_some_and(|(next, ..)| next > level);
        if i > 0 && body.is_empty() && !parent {
            continue;
        }
        let name = anchor(heading);
        let same = out.iter().filter(|s| s.heading == *heading).count();
        out.push(WikiSection {
            level: *level,
            anchor: if same > 0 && !name.is_empty() { format!("{name}-{same}") } else { name },
            folded: markdown::plain(&markdown::blocks(&body)).to_lowercase(),
            heading: heading.clone(),
            body,
        });
    }
    out
}

pub fn anchor(heading: &str) -> String {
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

fn snippet(body: &str, word: &str) -> String {
    const BEFORE: usize = 50;
    const LENGTH: usize = 160;
    let text: Vec<char> = markdown::plain(&markdown::blocks(body)).chars().collect();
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
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    hits.truncate(max);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use markdown::{Inline, blocks, inline, plain};

    #[test]
    fn code_comments_are_no_headings_f3() {
        let _why = br_testwhy::why!("documented: a comment in a code block of a guide page starts no section, so the page keeps its text and a link finds its heading (0.8.0 F3)");
        let text = "Intro\n\n## The panic key\n\n```\n## not a heading\n# 1. Check\n```\n";
        let got = sections(&text.lines().collect::<Vec<_>>());
        assert_eq!(vec!["", "the-panic-key"], got.iter().map(|s| s.anchor.as_str()).collect::<Vec<_>>());
        assert!(got[1].body.contains("## not a heading") && got[1].body.contains("# 1. Check"));
        let (page, section) = target("shortcuts.md#the-panic-key").expect("the guide has the page");
        assert_eq!("The panic key", page.sections[section].heading);
    }

    #[test]
    fn the_tree_keeps_every_word_of_the_guide_u7() {
        let _why = br_testwhy::why!("verified behavior: the syntax tree of the guide loses no word of a page, so window, command line and AI show the same text (0.8.0 U7)");
        let words = |t: &str| {
            t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect::<Vec<_>>()
        };
        for p in pages() {
            for s in &p.sections {
                let mut source = String::new();
                let mut rest = s.body.as_str();
                while let Some(i) = rest.find("](") {
                    source.push_str(&rest[..i]);
                    source.push(' ');
                    rest = rest[i..].split_once(')').map_or("", |(_, r)| r);
                }
                source.push_str(rest);
                let numbered = |l: &str| l.trim_start().trim_start_matches(|c: char| c.is_ascii_digit()).starts_with(". ");
                let source: Vec<String> = source
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("```"))
                    .map(|l| if numbered(l) { l.split_once(". ").unwrap().1.to_string() } else { l.to_string() })
                    .collect();
                assert_eq!(words(&source.join("\n")), words(&plain(&s.blocks())), "{} > {}", p.id, s.heading);
            }
        }
    }

    #[test]
    fn markdown_of_the_guide_u7() {
        let _why = br_testwhy::why!("verified behavior: nested lists, tables with | in code, links, notes and names with underscores are read as written (0.8.0 U7)");
        let got = blocks("1. One\n   - in `a|b`\n2. Two\n\n| K | V |\n|---|---|\n| `a|b` | x \\| y |\n\n> **Note:** see [Search](search.md#words).\n");
        let Block::List { start: Some(1), items } = &got[0] else { panic!("{got:?}") };
        assert_eq!(2, items.len());
        assert!(matches!(&items[0][1], Block::List { start: None, items } if items.len() == 1));
        let Block::Table { rows, .. } = &got[1] else { panic!("{got:?}") };
        assert_eq!(vec![vec![Inline::Code("a|b".into())], vec![Inline::Text("x | y".into())]], rows[0]);
        assert!(matches!(&got[2], Block::Note(b) if plain(b) == "Note: see Search."));
        assert_eq!(vec![Inline::Text("actions_per_minute 2 * 3".into())], inline("actions_per_minute 2 * 3"));
    }

    #[test]
    fn pages_are_found_by_id_title_and_near_names_u7() {
        let _why = br_testwhy::why!("verified behavior: a page of the guide is found by id or title, a wrong name gives near ones, and previous and next follow the contents (0.8.0 U7)");
        let first = &pages()[0];
        assert!(first.previous().is_none() && first.next().unwrap().previous().unwrap().id == first.id);
        assert!(pages().last().unwrap().next().is_none());
        assert_eq!("shortcuts", find_page("Keyboard Shortcuts").unwrap().id);
        assert!(find_page("shorcuts").is_none());
        assert_eq!("shortcuts", suggest("shorcuts", 3)[0].id);
        let page = page("shortcuts").unwrap();
        assert_eq!(page.section("panic"), page.section("the-panic-key"));
        assert!(page.section("panic").is_some() && page.section("nothing like it").is_none());
        assert_eq!(pages().len(), groups().iter().map(|g| g.pages.len()).sum::<usize>());
    }

    #[test]
    fn translations_keep_the_english_anchors_u7() {
        let _why = br_testwhy::why!("verified behavior: a translated guide page keeps the page name and the English anchors, and one with other headings is not used, so links work in every language (U7)");
        let head = "---\ntitle: Seite\nsummary: Kurz.\n---\n\nText\n\n";
        let english = parse("page", "---\ntitle: Page\nrelated: search\n---\n\nText\n\n## One thing\n\nA\n", None);
        let local = translate(&english, format!("{head}## Eine Sache\n\nB\n").leak()).expect("same headings");
        assert_eq!(("page", "Seite", "Kurz.", vec!["search"]), (local.id, local.title, local.summary, local.related));
        assert_eq!(("one-thing", "Eine Sache", "B"), (&*local.sections[1].anchor, &*local.sections[1].heading, &*local.sections[1].body));
        assert!(translate(&english, head).is_none());
        assert_eq!("shortcuts", page_in("shortcuts", "xx").expect("English instead").id);
    }
}
