// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The part of Markdown the user guide uses, as a syntax tree: headings, paragraphs, lists, tables, code and notes.

use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Code(String),
    Strong(Vec<Inline>),
    Emphasis(Vec<Inline>),
    Link { text: Vec<Inline>, to: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, text: Vec<Inline> },
    Paragraph(Vec<Inline>),
    List { start: Option<u32>, items: Vec<Vec<Block>> },
    Table { head: Vec<Vec<Inline>>, rows: Vec<Vec<Vec<Inline>>> },
    Code { language: String, text: String },
    Note(Vec<Block>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub block: Block,
    pub lines: Range<usize>,
}

pub const CONTROLS: &[&str] = &["log-level", "logs", "report-problem", "github-issues", "email"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(String),
    Controls(Vec<&'static str>),
}

fn controls(line: &str) -> Option<&str> {
    line.strip_prefix("<!-- controls:")?.strip_suffix("-->").map(str::trim)
}

fn known_controls(line: &str) -> Option<Vec<&'static str>> {
    controls(line)?.split(',').map(|name| CONTROLS.iter().find(|c| **c == name.trim()).copied()).collect()
}

pub fn parts(source: &str) -> Vec<Part> {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    let mut from = 0;
    let keep = |from: usize, to: usize, out: &mut Vec<Part>| {
        let part = lines[from..to].join("\n");
        if !part.trim().is_empty() {
            out.push(Part::Text(part.trim_matches('\n').to_string()));
        }
    };
    for node in parse_lines(&lines) {
        let start = node.lines.start;
        if let Some(names) = start.checked_sub(1).filter(|above| *above >= from).and_then(|above| known_controls(lines[above])) {
            keep(from, start - 1, &mut out);
            out.push(Part::Controls(names));
            from = node.lines.end;
        }
    }
    keep(from, lines.len(), &mut out);
    out
}

pub fn parse(source: &str) -> Vec<Node> {
    let lines: Vec<&str> = source.lines().collect();
    parse_lines(&lines)
}

pub fn blocks(source: &str) -> Vec<Block> {
    parse(source).into_iter().map(|n| n.block).collect()
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn heading(line: &str) -> Option<(u8, &str)> {
    let level = line.bytes().take_while(|b| *b == b'#').count();
    let text = line.get(level..)?.strip_prefix(' ')?;
    (1..=6).contains(&level).then(|| (level as u8, text.trim()))
}

fn marker(line: &str) -> Option<(Option<u32>, usize)> {
    let at = indent(line);
    let rest = &line[at..];
    if rest.starts_with("- ") || rest.starts_with("* ") {
        return Some((None, at + 2));
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let number = rest[..digits].parse().ok()?;
    rest[digits..].starts_with(". ").then_some((Some(number), at + digits + 2))
}

fn is_fence(line: &str) -> bool {
    line.trim_start().starts_with("```")
}

fn cells(line: &str) -> Vec<Vec<Inline>> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = line.strip_suffix('|').filter(|l| !l.ends_with('\\')).unwrap_or(line);
    let mut out = vec![String::new()];
    let mut code = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                out.last_mut().unwrap().push('|');
            }
            '|' if !code => out.push(String::new()),
            c => {
                code ^= c == '`';
                out.last_mut().unwrap().push(c);
            }
        }
    }
    out.iter().map(|c| inline(c.trim())).collect()
}

fn is_rule_row(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('|') && line.contains('-') && line.bytes().all(|b| matches!(b, b'|' | b'-' | b':' | b' '))
}

fn is_table(lines: &[&str], i: usize) -> bool {
    lines[i].trim_start().starts_with('|') && lines.get(i + 1).is_some_and(|l| is_rule_row(l))
}

fn starts_block(lines: &[&str], i: usize) -> bool {
    let line = lines[i];
    controls(line).is_some() || heading(line).is_some() || is_fence(line) || line.starts_with('>') || marker(line).is_some() || is_table(lines, i)
}

fn parse_lines(lines: &[&str]) -> Vec<Node> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() || controls(line).is_some() {
            i += 1;
            continue;
        }
        let from = i;
        let block = if let Some((level, text)) = heading(line) {
            i += 1;
            Block::Heading { level, text: inline(text) }
        } else if is_fence(line) {
            let cut = indent(line);
            i += 1;
            let first = i;
            while i < lines.len() && !is_fence(lines[i]) {
                i += 1;
            }
            let text: Vec<&str> = lines[first..i].iter().map(|l| l.get(cut.min(indent(l))..).unwrap_or(l)).collect();
            i = (i + 1).min(lines.len());
            Block::Code { language: line.trim_start().trim_start_matches('`').trim().to_string(), text: text.join("\n") }
        } else if line.starts_with('>') {
            while i < lines.len() && lines[i].starts_with('>') {
                i += 1;
            }
            let inner: Vec<&str> = lines[from..i].iter().map(|l| l[1..].strip_prefix(' ').unwrap_or(&l[1..])).collect();
            Block::Note(parse_lines(&inner).into_iter().map(|n| n.block).collect())
        } else if let Some((start, _)) = marker(line) {
            list(lines, &mut i, start, indent(line))
        } else if is_table(lines, i) {
            let head = cells(line);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() && lines[i].trim_start().starts_with('|') {
                let mut row = cells(lines[i]);
                row.resize(head.len(), Vec::new());
                rows.push(row);
                i += 1;
            }
            Block::Table { head, rows }
        } else {
            i += 1;
            while i < lines.len() && !lines[i].trim().is_empty() && !starts_block(lines, i) {
                i += 1;
            }
            Block::Paragraph(inline(&lines[from..i].iter().map(|l| l.trim()).collect::<Vec<_>>().join(" ")))
        };
        out.push(Node { block, lines: from..i });
    }
    out
}

fn list(lines: &[&str], i: &mut usize, start: Option<u32>, at: usize) -> Block {
    let mut items = Vec::new();
    while *i < lines.len() {
        let Some((number, inner)) = marker(lines[*i]) else {
            break;
        };
        if indent(lines[*i]) != at || number.is_some() != start.is_some() {
            break;
        }
        let mut item = vec![&lines[*i][inner..]];
        *i += 1;
        while *i < lines.len() {
            let line = lines[*i];
            let more = if line.trim().is_empty() {
                lines[*i + 1..].iter().find(|l| !l.trim().is_empty()).is_some_and(|l| indent(l) >= inner)
            } else {
                indent(line) >= inner || (indent(line) > at && marker(line).is_none())
            };
            if !more {
                break;
            }
            item.push(line.get(inner.min(indent(line))..).unwrap_or(""));
            *i += 1;
        }
        items.push(parse_lines(&item).into_iter().map(|n| n.block).collect());
        if lines.get(*i).is_some_and(|l| l.trim().is_empty())
            && let Some(next) = lines[*i..].iter().position(|l| !l.trim().is_empty())
            && marker(lines[*i + next]).is_some_and(|(n, _)| n.is_some() == start.is_some())
            && indent(lines[*i + next]) == at
        {
            *i += next;
        }
    }
    Block::List { start, items }
}

pub fn inline(source: &str) -> Vec<Inline> {
    let mut out: Vec<Inline> = Vec::new();
    let mut rest = source;
    let mut text = String::new();
    while let Some(c) = rest.chars().next() {
        let found = match c {
            '`' => rest[1..].find('`').map(|end| (Inline::Code(rest[1..=end].to_string()), end + 2)),
            '*' if rest.starts_with("**") => {
                rest[2..].find("**").filter(|end| *end > 0).map(|end| (Inline::Strong(inline(&rest[2..2 + end])), end + 4))
            }
            '*' if !rest[1..].starts_with(' ') => {
                rest[1..].find('*').filter(|end| *end > 0).map(|end| (Inline::Emphasis(inline(&rest[1..=end])), end + 2))
            }
            '[' => link(rest),
            _ => None,
        };
        if let Some((node, length)) = found {
            if !text.is_empty() {
                out.push(Inline::Text(std::mem::take(&mut text)));
            }
            out.push(node);
            rest = &rest[length..];
            continue;
        }
        rest = &rest[c.len_utf8()..];
        match rest.chars().next().filter(|n| c == '\\' && n.is_ascii_punctuation()) {
            Some(next) => {
                text.push(next);
                rest = &rest[1..];
            }
            None => text.push(c),
        }
    }
    if !text.is_empty() {
        out.push(Inline::Text(text));
    }
    out
}

fn link(source: &str) -> Option<(Inline, usize)> {
    let end = source.find("](")?;
    let label = &source[1..end];
    if label.contains(']') {
        return None;
    }
    let to = &source[end + 2..];
    let close = to.find(')')?;
    Some((Inline::Link { text: inline(label), to: to[..close].to_string() }, end + 3 + close))
}

pub fn text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for i in inlines {
        match i {
            Inline::Text(t) | Inline::Code(t) => out.push_str(t),
            Inline::Strong(v) | Inline::Emphasis(v) | Inline::Link { text: v, .. } => out.push_str(&text(v)),
        }
    }
    out
}

pub fn plain(blocks: &[Block]) -> String {
    let mut out = String::new();
    for block in blocks {
        let part = match block {
            Block::Heading { text: t, .. } | Block::Paragraph(t) => text(t),
            Block::List { items, .. } => items.iter().map(|i| plain(i)).collect::<Vec<_>>().join(" "),
            Block::Table { head, rows } => {
                std::iter::once(head).chain(rows).flatten().map(|c| text(c)).collect::<Vec<_>>().join(" ")
            }
            Block::Code { text, .. } => text.clone(),
            Block::Note(v) => plain(v),
        };
        for word in part.split_whitespace() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
    }
    out
}
