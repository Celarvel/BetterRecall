// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The user guide for AI clients: the contents, the short text of one page or section with the way to the next, and the search.

use std::fmt::Write;

use crate::{WikiPage, WikiSection, find_page, groups, page, pages, search, sections, short_text, suggest};

const MAX_HITS: usize = 8;
const MAX_QUERY: usize = 200;
const LONG_PAGE: usize = 6000;
const COMMON: &[&str] = &[
    "and", "are", "can", "did", "does", "for", "from", "get", "has", "have", "how", "into", "not", "the", "this", "that", "what", "when",
    "where", "which", "who", "why", "will", "with", "you", "your", "betterrecall",
];

pub fn answer(page: Option<&str>, section: Option<&str>, query: Option<&str>) -> Result<String, String> {
    let given = |v: Option<&str>| v.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let (name, section, query) = (given(page), given(section), given(query));
    let found = match &name {
        Some(name) => Some(find_page(name).ok_or_else(|| unknown_page(name))?),
        None => None,
    };
    if let Some(query) = query {
        return hits(&query, found);
    }
    match (found, section) {
        (Some(page), section) => page_text(page, section.as_deref()),
        (None, Some(_)) => Err("section needs page.".to_string()),
        (None, None) => Ok(contents()),
    }
}

pub fn contents() -> String {
    let mut out = String::from("# BetterRecall user guide\npage=<id> opens a page, query=<words> searches.\n");
    for group in groups() {
        let _ = writeln!(out, "\n## {}", group.name);
        for page in &group.pages {
            let _ = writeln!(out, "- {}: {}", page.id, about(page));
        }
    }
    out
}

fn about(page: &WikiPage) -> &'static str {
    let line = short_text(page.id).and_then(|(head, _)| head.lines().find_map(|l| l.strip_prefix("about:")));
    line.map_or(page.summary, str::trim)
}

fn short_sections(page: &WikiPage) -> Vec<WikiSection> {
    match short_text(page.id) {
        Some((_, body)) => sections(&body.lines().collect::<Vec<_>>()),
        None => page.sections.clone(),
    }
}

fn page_text(page: &WikiPage, section: Option<&str>) -> Result<String, String> {
    let short = WikiPage { sections: short_sections(page), ..page.clone() };
    let long = short.sections.iter().map(|s| s.body.len()).sum::<usize>() > LONG_PAGE;
    let (from, to) = match section {
        None if long => (0, 1),
        None => (0, short.sections.len()),
        Some(name) => {
            let at = short.section(name).ok_or_else(|| {
                format!("Page {} has no section \"{}\". Sections: {}", page.id, cut(name), section_names(&short.sections))
            })?;
            (at, short.section_end(at))
        }
    };
    let mut out = format!("# {} (page={})\n", page.title, page.id);
    for s in &short.sections[from..to] {
        if !s.heading.is_empty() {
            let _ = writeln!(out, "\n{} {}", "#".repeat(s.level.into()), s.heading);
        }
        if !s.body.is_empty() {
            let _ = writeln!(out, "{}", s.body);
        }
    }
    if long && section.is_none() {
        out.push_str("\nLong page: ask for one section.\n");
    }
    out.push_str("\n---\n");
    let names = section_names(&short.sections);
    if !names.is_empty() {
        let _ = writeln!(out, "sections: {names}");
    }
    let way = [("prev", page.previous()), ("next", page.next())];
    let way: Vec<String> = way.iter().filter_map(|(what, p)| Some(format!("{what}: {}", (*p)?.id))).collect();
    let _ = writeln!(out, "{}", way.join(" | "));
    let related: Vec<&str> = page.related_pages().iter().map(|p| p.id).collect();
    if !related.is_empty() {
        let _ = writeln!(out, "related: {}", related.join(", "));
    }
    Ok(out)
}

fn section_names(sections: &[WikiSection]) -> String {
    sections.iter().filter(|s| !s.anchor.is_empty()).map(|s| s.anchor.as_str()).collect::<Vec<_>>().join(", ")
}

fn hits(query: &str, only: Option<&WikiPage>) -> Result<String, String> {
    let query: String = query.chars().take(MAX_QUERY).collect();
    if let Some(line) = setting(&query) {
        return Ok(line);
    }
    let wanted = |id: &str| only.is_none_or(|p| p.id == id);
    let mut found = search(&query, usize::MAX);
    found.retain(|h| wanted(h.page));
    let some_words = found.is_empty();
    if some_words {
        let mut words: Vec<String> = query.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).filter(|w| w.chars().count() > 2 && !COMMON.contains(&w.as_str())).collect();
        words.sort();
        words.dedup();
        for word in words {
            let with_word: Vec<_> = search(&word, usize::MAX).into_iter().filter(|h| wanted(h.page)).collect();
            let rare = 1000 / with_word.len().max(1) as u32;
            for mut hit in with_word {
                hit.score += rare;
                match found.iter_mut().find(|f| f.page == hit.page && f.section == hit.section) {
                    Some(f) => f.score += hit.score,
                    None => found.push(hit),
                }
            }
        }
        found.sort_by_key(|h| std::cmp::Reverse(h.score));
    }
    if found.is_empty() {
        return Err(format!("The guide has nothing about \"{}\". Without arguments you get the list of pages.", cut(&query)));
    }
    let mut out = String::from(if some_words { "No section has all words. Closest:\n" } else { "" });
    for hit in found.iter().take(MAX_HITS) {
        let Some(page) = page(hit.page) else {
            continue;
        };
        let _ = write!(out, "- page={}", page.id);
        let anchor = &page.sections[hit.section].anchor;
        if !anchor.is_empty() && short_sections(page).iter().any(|s| s.anchor == *anchor) {
            let _ = write!(out, " section={anchor}");
        }
        let _ = writeln!(out, ": {}", hit.text);
    }
    Ok(out)
}

fn setting(key: &str) -> Option<String> {
    let page = pages().iter().find(|p| p.keys.iter().any(|k| k.eq_ignore_ascii_case(key)))?;
    let name = format!("`{}`", key.to_lowercase());
    short_sections(page).iter().find_map(|s| {
        let line = s.body.lines().find(|l| l.to_lowercase().contains(&name))?;
        let section = if s.anchor.is_empty() { String::new() } else { format!(" section={}", s.anchor) };
        Some(format!("- page={}{section}: {}\n", page.id, line.trim_start_matches("- ")))
    })
}

fn unknown_page(name: &str) -> String {
    let near: Vec<&str> = suggest(&cut(name), 5).iter().map(|p| p.id).collect();
    if near.is_empty() {
        return format!("No page \"{}\". Without arguments you get the list of pages.", cut(name));
    }
    format!("No page \"{}\". Closest: {}", cut(name), near.join(", "))
}

fn cut(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages;

    #[test]
    fn answers_stay_small_and_lead_on_u7() {
        let _why = br_testwhy::why!("verified behavior: the contents name every page, no answer holds a big part of the guide, and every page names the way on (0.8.0 U7)");
        let list = contents();
        assert!(list.len() < 4000, "{}", list.len());
        for p in pages() {
            assert!(list.contains(&format!("\n- {}: ", p.id)), "{}", p.id);
            assert!(short_text(p.id).is_some(), "{}", p.id);
            let text = answer(Some(p.id), None, None).unwrap();
            assert!(text.len() < LONG_PAGE + 1000 && text.contains("\n---\n"), "{}: {}", p.id, text.len());
            for s in short_sections(p).iter().filter(|s| !s.anchor.is_empty()) {
                let part = answer(Some(p.id), Some(&s.anchor), None).unwrap();
                assert!(part.contains(&s.heading) && part.len() < LONG_PAGE + 1000, "{}#{}: {}", p.id, s.anchor, part.len());
            }
            for key in &p.keys {
                assert!(answer(None, None, Some(key)).unwrap().contains(&format!("page={}", p.id)), "{key}");
            }
        }
    }

    #[test]
    fn wrong_names_say_what_there_is_u7() {
        let _why = br_testwhy::why!("verified behavior: a wrong page or section names what there is, a query with extra words still finds pages, and one without hits says so (0.8.0 U7)");
        assert!(answer(Some("shorcuts"), None, None).unwrap_err().contains("shortcuts"));
        assert!(answer(Some("storage"), Some("nope"), None).unwrap_err().contains("by-age, by-size"));
        assert!(answer(None, Some("by-age"), None).is_err());
        assert!(answer(None, None, Some("why is my replay black?")).unwrap().contains("page=replays"));
        assert!(answer(None, None, Some("zzzqq")).is_err());
        assert!(answer(Some(" "), None, None).unwrap().starts_with("# BetterRecall user guide"));
    }
}
