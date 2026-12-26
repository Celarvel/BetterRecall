// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The guide as plain ASCII text for the command line. The forms are listed in `docs/procedures/wiki-writing.md`.

use crate::markdown::{Block, Inline};
use crate::{WikiPage, WikiSearch, find, groups, page, suggest, target, typed};

pub const DEFAULT_WIDTH: usize = 80;
pub const COMMAND: &str = "betterrecall wiki";
const MIN_WIDTH: usize = 40;
const MIN_COLUMN: usize = 6;
const HITS: usize = 10;

const FOLDS: &[(&str, &str)] = &[
    ("\u{2018}\u{2019}\u{201a}\u{2032}", "'"),
    ("\u{201c}\u{201d}\u{201e}\u{00ab}\u{00bb}\u{2033}", "\""),
    ("\u{2010}\u{2011}\u{2012}\u{2013}\u{2014}\u{2212}", "-"),
    ("\u{00a0}\u{2009}\u{202f}", " "),
    ("\u{2022}\u{00b7}", "-"),
    ("\u{2026}", "..."),
    ("\u{00d7}", "x"),
    ("\u{2192}", "->"),
    ("\u{2190}", "<-"),
    ("\u{2264}", "<="),
    ("\u{2265}", ">="),
    ("\u{2248}", "~"),
    ("\u{00b0}", " degrees"),
    ("\u{00b5}\u{03bc}", "u"),
    ("àáâãäåāăạảấầẩẫậắằẳẵặ", "a"),
    ("ÀÁÂÃÄÅĀĂẠẢẤẦẨẪẬẮẰẲẴẶ", "A"),
    ("èéêëēĕẹẻẽếềểễệ", "e"),
    ("ÈÉÊËĒĔẸẺẼẾỀỂỄỆ", "E"),
    ("ìíîïīĩỉị", "i"),
    ("ÌÍÎÏĪĨỈỊ", "I"),
    ("òóôõöøōơọỏốồổỗộớờởỡợ", "o"),
    ("ÒÓÔÕÖØŌƠỌỎỐỒỔỖỘỚỜỞỠỢ", "O"),
    ("ùúûüūũưụủứừửữự", "u"),
    ("ÙÚÛÜŪŨƯỤỦỨỪỬỮỰ", "U"),
    ("ýÿỳỵỷỹ", "y"),
    ("ÝỲỴỶỸ", "Y"),
    ("ñ", "n"),
    ("Ñ", "N"),
    ("ç", "c"),
    ("Ç", "C"),
    ("đ", "d"),
    ("Đ", "D"),
    ("ß", "ss"),
];

pub fn ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            out.push_str(FOLDS.iter().find(|(from, _)| from.contains(c)).map_or("?", |(_, to)| to));
        }
    }
    out
}

fn link_name(to: &str) -> String {
    match target(to) {
        Some((page, 0)) => format!("[{}]", page.id),
        Some((page, section)) => format!("[{} {}]", page.id, page.sections[section].anchor),
        None => format!("({to})"),
    }
}

fn line_of(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for i in inlines {
        match i {
            Inline::Text(t) | Inline::Code(t) => out.push_str(&ascii(t)),
            Inline::Strong(v) | Inline::Emphasis(v) => out.push_str(&line_of(v)),
            Inline::Link { text, to } if to.strip_prefix("mailto:").is_some_and(|address| address == line_of(text)) => {
                out.push_str(&line_of(text));
            }
            Inline::Link { text, to } => {
                out.push_str(&line_of(text));
                out.push(' ');
                out.push_str(&ascii(&link_name(to)));
            }
        }
    }
    out
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() || out.is_empty() {
        out.push(line);
    }
    out
}

fn wrap_cell(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for mut line in wrap(text, width) {
        while line.len() > width {
            let rest = line.split_off(width);
            out.push(line);
            line = rest;
        }
        out.push(line);
    }
    out
}

fn table(head: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>], width: usize) -> Vec<String> {
    let rows: Vec<Vec<String>> =
        std::iter::once(head).chain(rows.iter().map(Vec::as_slice)).map(|r| r.iter().map(|c| line_of(c)).collect()).collect();
    let widest = |i: usize, f: &dyn Fn(&str) -> usize| rows.iter().map(|r| f(&r[i])).max().unwrap_or(0).max(1);
    let mut widths: Vec<usize> = (0..head.len()).map(|i| widest(i, &|c| c.len())).collect();
    let words: Vec<usize> =
        (0..head.len()).map(|i| widest(i, &|c| c.split_whitespace().map(str::len).max().unwrap_or(0)).max(MIN_COLUMN)).collect();
    let room = width.saturating_sub(2 * (head.len().max(1) - 1)).max(head.len());
    while widths.iter().sum::<usize>() > room {
        let spare = (0..widths.len()).filter(|i| widths[*i] > words[*i]).max_by_key(|i| widths[*i]);
        let i = spare.or_else(|| (0..widths.len()).max_by_key(|i| widths[*i])).unwrap();
        widths[i] -= 1;
    }
    let mut out = Vec::new();
    let rows: Vec<Vec<Vec<String>>> =
        rows.iter().map(|r| r.iter().zip(&widths).map(|(c, w)| wrap_cell(c, *w)).collect()).collect();
    let apart = rows.iter().flatten().any(|c| c.len() > 1);
    for (n, cells) in rows.iter().enumerate() {
        if apart && n > 1 {
            out.push(String::new());
        }
        for k in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
            let line: Vec<String> =
                cells.iter().zip(&widths).map(|(c, w)| format!("{:<w$}", c.get(k).map_or("", String::as_str))).collect();
            out.push(line.join("  ").trim_end().to_string());
        }
        if n == 0 {
            out.push(widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("  "));
        }
    }
    out
}

fn block_lines(block: &Block, width: usize) -> Vec<String> {
    match block {
        Block::Heading { level, text } => vec![heading(*level, &line_of(text))],
        Block::Paragraph(text) => wrap(&line_of(text), width),
        Block::List { start, items } => {
            let mut out = Vec::new();
            for (n, item) in items.iter().enumerate() {
                let mark = start.map_or("- ".to_string(), |s| format!("{}. ", s as usize + n));
                let pad = " ".repeat(mark.len());
                let inner = blocks_lines(item, width.saturating_sub(mark.len()).max(MIN_COLUMN), false);
                out.extend(inner.into_iter().enumerate().map(|(i, l)| match i {
                    0 => format!("{mark}{l}"),
                    _ if l.is_empty() => l,
                    _ => format!("{pad}{l}"),
                }));
            }
            out
        }
        Block::Table { head, rows } => table(head, rows, width),
        Block::Code { text, .. } => {
            text.lines().map(|l| if l.is_empty() { String::new() } else { format!("    {}", ascii(l)) }).collect()
        }
        Block::Note(inner) => {
            blocks_lines(inner, width.saturating_sub(2), true).into_iter().map(|l| format!("! {l}").trim_end().to_string()).collect()
        }
    }
}

fn blocks_lines(blocks: &[Block], width: usize, spaced: bool) -> Vec<String> {
    let mut out = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 && (spaced || !matches!(block, Block::List { .. })) {
            out.push(String::new());
        }
        out.extend(block_lines(block, width));
    }
    out
}

pub fn heading(level: u8, text: &str) -> String {
    let text = ascii(text);
    match level {
        1 => format!("===== {text} ====="),
        2 => format!("--- {text} ---"),
        _ => format!("-- {text} --"),
    }
}

pub fn blocks_text(blocks: &[Block], width: usize) -> String {
    joined(blocks_lines(blocks, width, true))
}

fn joined(lines: Vec<String>) -> String {
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn commands(rows: &[(String, String)], width: usize) -> Vec<String> {
    let left = rows.iter().map(|(c, _)| c.len()).max().unwrap_or(0);
    let mut out = Vec::new();
    for (command, text) in rows {
        let text = ascii(text);
        if left + 4 + MIN_COLUMN * 3 > width {
            out.push(format!("  {command}"));
            out.extend(wrap(&text, width.saturating_sub(6)).into_iter().map(|l| format!("      {l}")));
            continue;
        }
        for (i, line) in wrap(&text, width - left - 4).into_iter().enumerate() {
            let command = if i == 0 { command.as_str() } else { "" };
            out.push(format!("  {command:<left$}  {line}"));
        }
    }
    out
}

pub fn contents_text(width: usize) -> String {
    let width = width.max(MIN_WIDTH);
    let mut out = vec![heading(1, "BetterRecall user guide"), String::new()];
    out.extend(wrap(&format!("Read a page: {COMMAND} <page> [section]. Search: {COMMAND} --search <words>."), width));
    let left = groups().iter().flat_map(|g| &g.pages).map(|p| p.id.len()).max().unwrap_or(0);
    for group in groups() {
        out.extend([String::new(), heading(2, group.name)]);
        let rows: Vec<_> = group.pages.iter().map(|p| (format!("{:<left$}", p.id), p.summary.to_string())).collect();
        out.extend(commands(&rows, width));
    }
    joined(out)
}

pub fn page_text(page: &WikiPage, section: Option<usize>, width: usize) -> String {
    let width = width.max(MIN_WIDTH);
    let mut out = vec![heading(1, page.title), String::new()];
    let shown = match section {
        Some(i) => i..page.section_end(i),
        None => {
            out.extend(wrap(&ascii(page.summary), width));
            0..page.sections.len()
        }
    };
    for (n, s) in page.sections[shown].iter().enumerate() {
        if !s.heading.is_empty() {
            if n > 0 || section.is_none() {
                out.push(String::new());
            }
            out.push(heading(s.level, &s.heading));
        }
        if !s.body.is_empty() {
            out.push(String::new());
            out.extend(blocks_lines(&s.blocks(), width, true));
        }
    }
    let mut more: Vec<(String, String)> = Vec::new();
    if section.is_some() {
        more.push((format!("{COMMAND} {}", page.id), format!("The whole page: {}", page.title)));
    }
    let way = [("Previous", page.previous()), ("Next", page.next())];
    let on_way = |id: &str| way.iter().any(|(_, p)| p.is_some_and(|p| p.id == id));
    more.extend(page.related_pages().iter().filter(|p| !on_way(p.id)).map(|p| (format!("{COMMAND} {}", p.id), p.title.to_string())));
    for (name, p) in way {
        more.extend(p.map(|p| (format!("{COMMAND} {}", p.id), format!("{name}: {}", p.title))));
    }
    out.extend([String::new(), heading(2, "See also")]);
    out.extend(commands(&more, width));
    joined(out)
}

pub fn search_text(query: &str, width: usize) -> Option<String> {
    let width = width.max(MIN_WIDTH);
    let WikiSearch { hits, all_words, .. } = find(query);
    if hits.is_empty() {
        return None;
    }
    let mut out = vec![heading(1, &format!("Search: {}", typed(query)))];
    if !all_words {
        out.extend([String::new(), "No section has all these words. Closest:".to_string()]);
    }
    for hit in hits.into_iter().take(HITS) {
        let section = page(hit.page).map_or("", |p| p.sections[hit.section].anchor.as_str());
        out.extend([String::new(), ascii(&hit.title)]);
        out.extend(wrap(&ascii(&hit.text), width - 2).into_iter().map(|l| format!("  {l}")));
        out.push(format!("  {COMMAND} {} {section}", hit.page).trim_end().to_string());
    }
    Some(joined(out))
}

pub fn unknown_page_text(name: &str) -> String {
    let near = suggest(name, 3);
    let mut out = vec![format!("The user guide has no page \"{}\".", ascii(&typed(name)))];
    if !near.is_empty() {
        out.push("Did you mean:".to_string());
        out.extend(commands(&near.iter().map(|p| (format!("{COMMAND} {}", p.id), p.title.to_string())).collect::<Vec<_>>(), DEFAULT_WIDTH));
    }
    out.push(format!("All pages: {COMMAND}"));
    joined(out)
}

pub fn unknown_section_text(page: &WikiPage, name: &str) -> String {
    let near = page.sections_like(name);
    let what = if near.is_empty() { "no section" } else { "more than one section like" };
    let mut out = vec![format!("The page \"{}\" has {what} \"{}\".", ascii(page.title), ascii(&typed(name)))];
    let rows: Vec<(String, String)> = page
        .sections
        .iter()
        .enumerate()
        .filter(|(i, s)| if near.is_empty() { !s.anchor.is_empty() } else { near.contains(i) })
        .map(|(_, s)| s)
        .map(|s| (format!("{COMMAND} {} {}", page.id, s.anchor), s.heading.clone()))
        .collect();
    if !rows.is_empty() {
        out.push(if near.is_empty() { "Its sections:" } else { "Did you mean:" }.to_string());
        out.extend(commands(&rows, DEFAULT_WIDTH));
    }
    joined(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{find_page, markdown::blocks, pages};

    fn text(markdown: &str) -> String {
        blocks_text(&blocks(markdown), 40)
    }

    #[test]
    fn each_element_has_one_form_u7() {
        let _why = br_testwhy::why!("documented: the forms of docs/procedures/wiki-writing.md; the same Markdown always gives the same command line text (0.8.0 U7, D-62)");
        for (from, to) in [
            ("## Heading", "--- Heading ---\n"),
            ("### Heading", "-- Heading --\n"),
            ("**bold**, *slanted*, `code`", "bold, slanted, code\n"),
            ("- one\n- two\n  - inner", "- one\n- two\n  - inner\n"),
            ("1. one\n2. two", "1. one\n2. two\n"),
            ("[Search](search.md)", "Search [search]\n"),
            ("[panic](shortcuts.md#the-panic-key)", "panic [shortcuts the-panic-key]\n"),
            ("[site](https://celarvel.com)", "site (https://celarvel.com)\n"),
            ("```\nrun  this\n```", "    run  this\n"),
            ("> **Note:** Mind this.", "! Note: Mind this.\n"),
            ("| Key | Text |\n|---|---|\n| `a` | b |", "Key  Text\n---  ----\na    b\n"),
            ("C\u{1ed1}c \u{2026} 1 \u{2192} 2", "Coc ... 1 -> 2\n"),
        ] {
            assert_eq!(to, text(from), "{from}");
        }
    }

    #[test]
    fn every_page_is_clean_ascii_in_its_width_u7() {
        let _why = br_testwhy::why!("verified behavior: every page of the guide becomes plain ASCII without Markdown marks and no text line is wider than the console, unless one word is (0.8.0 U7)");
        for width in [40, 80, 120] {
            for p in pages() {
                for section in std::iter::once(None).chain((0..p.sections.len()).map(Some)) {
                    let text = page_text(p, section, width);
                    assert!(text.is_ascii() && !text.contains('?') || text.matches('?').count() <= p.sections.iter().map(|s| s.body.matches('?').count()).sum::<usize>(), "{}", p.id);
                    for line in text.lines().filter(|l| !l.starts_with("    ")) {
                        assert!(!line.contains("**") && !line.contains('`') && !line.contains("](") && !line.starts_with('#'), "{}: {line}", p.id);
                        assert!(line.len() <= width || line.trim_start().split("  ").next().is_some_and(|w| w.split_whitespace().any(|w| w.len() + 12 > width)) || line.starts_with("--") || line.starts_with("=="), "{} at {width}: {line}", p.id);
                    }
                }
            }
        }
    }

    #[test]
    fn see_also_names_a_page_once_u7() {
        let _why = br_testwhy::why!("U7 review 10: a related page that is also the next or previous one stood twice below See also");
        for p in pages() {
            let text = page_text(p, None, 120);
            let (_, more) = text.split_once("--- See also ---\n").unwrap();
            let mut seen: Vec<&str> = more.lines().filter_map(|l| l.trim_start().split("  ").next()).collect();
            let all = seen.len();
            seen.sort();
            seen.dedup();
            assert_eq!(all, seen.len(), "{more}");
        }
    }

    #[test]
    fn wrong_names_get_commands_that_work_u7() {
        let _why = br_testwhy::why!("verified behavior: a wrong page or section of the guide answers with commands that exist (0.8.0 U7)");
        assert!(unknown_page_text("shorcuts").contains("betterrecall wiki shortcuts "));
        assert!(unknown_section_text(find_page("shortcuts").unwrap(), "x").contains("betterrecall wiki shortcuts the-panic-key"));
        assert!(search_text("panic", 80).unwrap().contains("betterrecall wiki shortcuts the-panic-key\n"));
        assert!(search_text("qqzzxx", 80).is_none());
        assert!(search_text("panic qqzzxx", 80).unwrap().contains("No section has all these words."));
        assert!(!unknown_page_text("a\u{1b}[2J").contains('\u{1b}'));
        assert!(contents_text(80).lines().all(|l| l.len() <= 80));
    }
}
