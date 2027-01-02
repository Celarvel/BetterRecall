// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The user guide for AI clients: the contents, the short text of one page or section with the way to the next, and the search.

use std::fmt::Write;

use crate::{WikiPage, WikiSearch, WikiSection, find_in, find_page, groups, page, pages, sections, short_text, suggest, typed};

const MAX_HITS: usize = 8;
const MAX_QUERY: usize = 200;
const LONG_PAGE: usize = 6000;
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
            let at = match short.sections_like(name)[..] {
                [only] => only,
                [] => {
                    let all = section_names(&short.sections);
                    return Err(format!("Page {} has no section \"{}\". Sections: {all}", page.id, typed(name)));
                }
                ref more => {
                    let near: Vec<&str> = more.iter().map(|i| short.sections[*i].anchor.as_str()).collect();
                    return Err(format!("Page {} has more than one section like \"{}\": {}", page.id, typed(name), near.join(", ")));
                }
            };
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
    let WikiSearch { hits: found, all_words, .. } = find_in(&query, only.map(|p| p.id));
    if found.is_empty() {
        if let Some(page) = only {
            return Err(format!("Page {} has nothing about \"{}\". Without page the whole guide is searched.", page.id, typed(&query)));
        }
        return Err(format!("The guide has nothing about \"{}\". Without arguments you get the list of pages.", typed(&query)));
    }
    let mut out = String::from(match only {
        _ if all_words => "",
        Some(_) => "No section of this page has all words. Closest:\n",
        None => "No section has all words. Closest:\n",
    });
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
    let near: Vec<&str> = suggest(&typed(name), 5).iter().map(|p| p.id).collect();
    if near.is_empty() {
        return format!("No page \"{}\". Without arguments you get the list of pages.", typed(name));
    }
    format!("No page \"{}\". Closest: {}", typed(name), near.join(", "))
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
                let line = answer(None, None, Some(key)).unwrap().to_lowercase();
                assert!(line.contains(&format!("`{}`", key.to_lowercase())) && line.contains("default"), "{key}: {line}");
            }
        }
    }

    #[test]
    fn developer_mode_is_not_in_the_guide_u7() {
        let _why = br_testwhy::why!("documented: Developer Mode is left out of the guide in window, command line and MCP (0.8.0 D-66)");
        assert!(crate::page("developer-mode").is_none());
        for query in ["developer.mode", "inference.fake", "notifications.show.developerMode", "developer mode"] {
            assert!(crate::page_of_key(query).is_none());
            let said = answer(None, None, Some(query)).unwrap_or_default().to_lowercase();
            assert!(!said.contains("developer") && !said.contains("fake inference"), "{query}: {said}");
        }
        for p in pages() {
            assert!(!answer(Some(p.id), None, None).unwrap().to_lowercase().contains("developer mode"), "{}", p.id);
            assert!(p.sections.iter().all(|s| !s.folded.contains("developer mode")), "{}", p.id);
        }
    }

    #[test]
    fn wrong_names_say_what_there_is_u7() {
        let _why = br_testwhy::why!("verified behavior: a wrong page or section names what there is, a query with extra words still finds pages, and one without hits says so (0.8.0 U7)");
        assert!(answer(Some("shorcuts"), None, None).unwrap_err().contains("shortcuts"));
        assert!(answer(Some("storage"), Some("nope"), None).unwrap_err().contains("by-age, by-size"));
        assert!(answer(Some("storage"), Some("by"), None).unwrap_err().contains("more than one"));
        assert!(answer(None, Some("by-age"), None).is_err());
        assert!(answer(None, None, Some("why is my replay black?")).unwrap().contains("page=replays"));
        assert!(answer(None, None, Some("zzzqq")).is_err());
        assert!(answer(Some(" "), None, None).unwrap().starts_with("# BetterRecall user guide"));
    }

    #[test]
    fn a_page_is_searched_by_itself_s26_d7() {
        let _why = br_testwhy::why!("sweep 26 D7: with a page and a query, the whole guide was searched and then cut to the page, so a page with some of the words said it had nothing when another page had all of them; only the asked page is searched");
        let mut cases = 0;
        for heading in pages().iter().flat_map(|p| &p.sections).map(|s| &s.heading) {
            let whole = crate::find(heading);
            if !whole.all_words || setting(heading).is_some() {
                continue;
            }
            for p in pages().iter().filter(|p| whole.hits.iter().all(|h| h.page != p.id)) {
                if find_in(heading, Some(p.id)).hits.is_empty() {
                    continue;
                }
                cases += 1;
                let said = answer(Some(p.id), None, Some(heading)).unwrap_or_else(|e| panic!("{heading}: {e}"));
                assert!(said.starts_with("No section of this page has all words.") && said.contains(&format!("- page={}", p.id)), "{}: {heading}: {said}", p.id);
            }
        }
        assert!(cases > 0, "no heading has some of its words on another page");
    }
}
