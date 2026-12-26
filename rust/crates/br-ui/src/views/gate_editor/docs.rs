// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The two documents of the Recall Gate Editor as places to find: sections, and single rows of their tables.

use std::sync::LazyLock;

use br_wiki::markdown::{self, Block, Node};

use crate::views::settings_schema::is_whole_word;

const CODE: &str = include_str!("../../../../../../docs/system/recall-gate/code.md");
const VISUAL: &str = include_str!("../../../../../../docs/system/recall-gate/visual.md");
const SECTION_CHARS: usize = 300;
const ROW_CHARS: usize = 120;
const CARD_CHARS: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doc {
    Visual,
    Code,
}

pub struct Section {
    pub heading: String,
    pub text: String,
}

pub struct Place {
    pub section: usize,
    pub row: Option<String>,
    line: String,
    pub about: String,
    pub meant: Vec<String>,
}

pub struct Parts {
    pub sections: Vec<Section>,
    pub places: Vec<Place>,
}

static PARTS: LazyLock<[Parts; 2]> = LazyLock::new(|| [parts(VISUAL), parts(CODE)]);

impl Doc {
    pub const ALL: [Doc; 2] = [Doc::Visual, Doc::Code];

    pub fn source(self) -> &'static str {
        match self {
            Doc::Visual => VISUAL,
            Doc::Code => CODE,
        }
    }

    pub fn parts(self) -> &'static Parts {
        &PARTS[self as usize]
    }

    pub fn place(self, place: usize) -> &'static Place {
        &self.parts().places[place]
    }

    pub fn title(self, place: usize) -> String {
        let p = self.place(place);
        let heading = &self.parts().sections[p.section].heading;
        p.row.as_ref().map_or_else(|| heading.clone(), |row| format!("{heading} > {row}"))
    }

    pub fn sections_with(self, text: &str, whole_words: bool) -> Vec<usize> {
        let text = text.trim().to_lowercase();
        let sections = self.parts().sections.iter().enumerate();
        let (mut exact, partly): (Vec<_>, Vec<_>) = sections
            .filter(|(_, s)| s.text.to_lowercase().contains(&text))
            .partition(|(_, s)| is_whole_word(&s.text, &text));
        if !whole_words {
            exact.extend(partly);
        }
        exact.into_iter().map(|(i, _)| i).collect()
    }

    pub fn find(self, place: usize, shown: &str) -> Option<std::ops::Range<usize>> {
        let p = self.place(place);
        let line = |from: usize, start: &str| {
            let at = shown[from..].match_indices(start).map(|(at, _)| from + at).find(|at| *at == 0 || shown[..*at].ends_with('\n'))?;
            Some(at..shown[at..].find('\n').map_or(shown.len(), |end| at + end))
        };
        let heading = line(0, &format!("{}\n", self.parts().sections[p.section].heading))?;
        if p.row.is_some() { line(heading.end, &p.line) } else { Some(heading) }
    }
}

fn first(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect::<String>().trim().to_string()
}

fn start_of(text: &str) -> String {
    let Some((end, _)) = text.char_indices().nth(CARD_CHARS) else {
        return text.to_string();
    };
    let end = text[..end].rfind(' ').unwrap_or(end);
    format!("{}\u{2026}", text[..end].trim_end())
}

fn body(nodes: &[Node]) -> String {
    let names = |code: &str| code.lines().filter_map(|l| Some(l.strip_prefix("name = \"")?.strip_suffix('"')?.replace('-', " "))).collect::<Vec<_>>();
    let texts = nodes.iter().filter_map(|n| match &n.block {
        Block::Heading { .. } | Block::Table { .. } => None,
        Block::Code { text, .. } => Some(names(text).join(", ")),
        block => Some(markdown::plain(std::slice::from_ref(block))),
    });
    texts.filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

fn parts(source: &str) -> Parts {
    let lines: Vec<&str> = source.lines().collect();
    let nodes = markdown::parse(source);
    let is_start = |n: &Node| matches!(n.block, Block::Heading { level: 2..=3, .. });
    let mut starts: Vec<usize> = nodes.iter().enumerate().filter(|(_, n)| is_start(n)).map(|(i, _)| i).collect();
    starts.insert(0, 0);
    let title = nodes.first().map_or_else(String::new, |n| markdown::plain(std::slice::from_ref(&n.block)));
    let (mut sections, mut places, mut rows) = (Vec::new(), Vec::new(), Vec::new());
    for (section, from) in starts.iter().enumerate() {
        let to = starts.get(section + 1).copied().unwrap_or(nodes.len());
        let last = nodes.get(to).map_or(lines.len(), |n| n.lines.start);
        let own = &nodes[*from..to];
        let heading = own.first().map_or_else(String::new, |n| markdown::plain(std::slice::from_ref(&n.block)));
        let body = body(own);
        let name = if section == 0 { title.clone() } else { format!("{title}. {heading}") };
        places.push(Place {
            section,
            row: None,
            line: String::new(),
            about: start_of(&body),
            meant: vec![name, format!("{heading}. {}", first(&body, SECTION_CHARS))],
        });
        for node in own {
            let Block::Table { rows: table, .. } = &node.block else {
                continue;
            };
            for cells in table {
                let mut cells = cells.iter().map(|c| markdown::text(c)).filter(|c| !c.is_empty());
                let Some(row) = cells.next() else {
                    continue;
                };
                let rest: Vec<String> = cells.collect();
                let meant = vec![format!("{heading}. {row}. {}", first(&rest.join(". "), ROW_CHARS))];
                let line = rest.first().map_or_else(|| row.clone(), |second| format!("{row} {second}"));
                rows.push(Place { section, row: Some(row), line, about: rest.last().map_or_else(String::new, |last| start_of(last)), meant });
            }
        }
        sections.push(Section { heading, text: lines[nodes[*from].lines.start..last].join("\n") });
    }
    places.append(&mut rows);
    Parts { sections, places }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_opens_in_its_table_and_not_in_the_example_above() {
        let _why = br_testwhy::why!("98db797f review 3: the row `version` opened at the line version = 1 of the example above its table; a row is found by its first two cells");
        let place = Doc::Code.parts().places.iter().position(|p| p.row.as_deref() == Some("version")).unwrap();
        let shown = "File layout\nversion = 1\nKey Type Default Notes\nversion integer required Must be 1.\n";
        assert_eq!("version integer required Must be 1.", &shown[Doc::Code.find(place, shown).unwrap()]);
    }
}
