// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The contents tree of the user guide: group > page > heading, which branches are open, its keys and its movement.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use br_wiki::{WikiHit, WikiPage, groups};

use crate::motion::{self, Tween};

pub const ROW_H: f32 = 32.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Group(usize),
    Page(&'static str),
    Heading(&'static str, usize),
}

#[derive(Debug, Clone)]
pub struct Branch {
    pub key: Key,
    pub children: Vec<Branch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub key: Key,
    pub parent: Option<Key>,
    pub branch: bool,
    pub open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    To(Key),
    Open(Key, bool),
    Use(Key),
}

fn headings(page: &'static WikiPage, keep: &dyn Fn(usize) -> bool) -> Vec<Branch> {
    let mut out: Vec<Branch> = Vec::new();
    let mut above = None;
    for (i, s) in page.sections.iter().enumerate().skip(1) {
        let new = |i| Branch { key: Key::Heading(page.id, i), children: Vec::new() };
        if s.level <= 2 {
            above = Some(i);
        }
        if !keep(i) {
            continue;
        }
        match above.filter(|_| s.level > 2) {
            Some(parent) => {
                if out.last().is_none_or(|b| b.key != Key::Heading(page.id, parent)) {
                    out.push(new(parent));
                }
                out.last_mut().unwrap().children.push(new(i));
            }
            None => out.push(new(i)),
        }
    }
    out
}

pub fn branches(hits: Option<&[WikiHit]>) -> Vec<Branch> {
    let mut out = Vec::new();
    for (g, group) in groups().iter().enumerate() {
        let children: Vec<Branch> = group
            .pages
            .iter()
            .filter(|p| hits.is_none_or(|h| h.iter().any(|h| h.page == p.id)))
            .map(|p| Branch {
                key: Key::Page(p.id),
                children: headings(p, &|i| hits.is_none_or(|h| h.iter().any(|h| h.page == p.id && h.section == i))),
            })
            .collect();
        if !children.is_empty() {
            out.push(Branch { key: Key::Group(g), children });
        }
    }
    out
}

#[derive(Debug, Default)]
pub struct TreeState {
    open: HashSet<Key>,
    shut: HashSet<Key>,
    followed: Option<Key>,
    moves: HashMap<Key, Tween>,
    pub all_open: bool,
}

impl TreeState {
    pub fn is_open(&self, key: Key) -> bool {
        if self.all_open { !self.shut.contains(&key) } else { self.open.contains(&key) }
    }

    pub fn set_open(&mut self, key: Key, open: bool) {
        if self.all_open {
            if open { self.shut.remove(&key) } else { self.shut.insert(key) };
            return;
        }
        if open {
            self.open.insert(key);
        } else {
            self.open.remove(&key);
        }
        if self.followed == Some(key) {
            self.followed = None;
        }
    }

    pub fn follow(&mut self, page: &'static WikiPage) {
        let key = Key::Page(page.id);
        if self.followed == Some(key) {
            return;
        }
        if let Some(old) = self.followed.take() {
            self.open.remove(&old);
        }
        if let Some(g) = groups().iter().position(|g| g.name == page.group) {
            self.open.insert(Key::Group(g));
        }
        if self.open.insert(key) {
            self.followed = Some(key);
        }
    }

    pub fn filter(&mut self, on: bool) {
        self.all_open = on;
        self.shut.clear();
        self.moves.clear();
    }

    pub fn part(&mut self, key: Key, now: Instant, reduced: bool) -> (f32, bool) {
        let target = if self.is_open(key) { 1.0 } else { 0.0 };
        self.moves.entry(key).or_insert_with(|| Tween::new(target, motion::NORMAL)).step(target, now, reduced)
    }

    pub fn rows(&self, branches: &[Branch]) -> Vec<Row> {
        let mut out = Vec::new();
        self.add_rows(branches, None, &mut out);
        out
    }

    fn add_rows(&self, branches: &[Branch], parent: Option<Key>, out: &mut Vec<Row>) {
        for b in branches {
            let open = self.is_open(b.key);
            out.push(Row { key: b.key, parent, branch: !b.children.is_empty(), open });
            if open {
                self.add_rows(&b.children, Some(b.key), out);
            }
        }
    }
}

pub fn tree_key(rows: &[Row], cursor: Option<Key>, key: &str) -> Option<Step> {
    let last = rows.len().checked_sub(1)?;
    let Some(at) = cursor.and_then(|c| rows.iter().position(|r| r.key == c)) else {
        return matches!(key, "up" | "down" | "home" | "end" | "left" | "right").then(|| Step::To(rows[0].key));
    };
    let row = rows[at];
    let to = |i: usize| Some(Step::To(rows[i].key));
    match key {
        "up" => to(at.saturating_sub(1)),
        "down" => to((at + 1).min(last)),
        "home" => to(0),
        "end" => to(last),
        "right" if row.branch && !row.open => Some(Step::Open(row.key, true)),
        "right" if row.branch => to((at + 1).min(last)),
        "left" if row.branch && row.open => Some(Step::Open(row.key, false)),
        "left" => Some(Step::To(row.parent.unwrap_or(row.key))),
        "right" => Some(Step::To(row.key)),
        "enter" | "space" => Some(Step::Use(row.key)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use br_wiki::page;

    #[test]
    fn the_tree_follows_the_open_page_u7() {
        let _why = br_testwhy::why!("verified behavior: opening a page opens its group and shows its headings, the next page closes them again, and what the user opened stays (0.8.0 U7)");
        let all = branches(None);
        let mut t = TreeState::default();
        assert_eq!(t.rows(&all).len(), groups().len());
        let (first, second) = (page("shortcuts").unwrap(), page("privacy").unwrap());
        t.follow(first);
        assert!(t.is_open(Key::Page("shortcuts")) && t.rows(&all).iter().any(|r| r.key == Key::Heading("shortcuts", 1)));
        t.follow(second);
        assert!(!t.is_open(Key::Page("shortcuts")) && t.is_open(Key::Page("privacy")));
        t.set_open(Key::Page("shortcuts"), true);
        t.follow(first);
        t.follow(second);
        assert!(t.is_open(Key::Page("shortcuts")), "opened by hand");
    }

    #[test]
    fn a_search_keeps_the_heading_above_and_closes_at_once_u7() {
        let _why = br_testwhy::why!("U7 review 8: a found ### heading hung below the wrong ## heading, and a branch closed during a search closed only after it");
        let page = page("gate-code").unwrap();
        let (low, high) = (page.section("actions").unwrap(), page.section("steps").unwrap());
        let hit = |section| WikiHit { page: page.id, section, title: String::new(), text: String::new(), score: 1 };
        let list = branches(Some(&[hit(1), hit(low)]));
        let heads = &list[0].children[0].children;
        assert_eq!(vec![Key::Heading(page.id, 1), Key::Heading(page.id, high)], heads.iter().map(|b| b.key).collect::<Vec<_>>());
        assert_eq!(Key::Heading(page.id, low), heads[1].children[0].key);
        let mut t = TreeState::default();
        t.set_open(list[0].key, true);
        t.filter(true);
        t.set_open(list[0].key, false);
        assert_eq!(1, t.rows(&list).len());
        t.filter(false);
        assert!(t.is_open(list[0].key), "as before the search");
    }

    #[test]
    fn keys_move_through_the_tree_u7() {
        let _why = br_testwhy::why!("verified behavior: arrows, Home, End and Enter work in the contents tree as in Windows (0.8.0 U7)");
        let all = branches(None);
        let mut t = TreeState::default();
        let group = Key::Group(0);
        let rows = t.rows(&all);
        assert_eq!(Some(Step::To(group)), tree_key(&rows, None, "down"));
        assert_eq!(Some(Step::Open(group, true)), tree_key(&rows, Some(group), "right"));
        t.set_open(group, true);
        let rows = t.rows(&all);
        let Some(Step::To(child)) = tree_key(&rows, Some(group), "right") else { panic!() };
        assert_eq!(rows[1].key, child);
        assert_eq!(Some(Step::To(group)), tree_key(&rows, Some(child), "left"));
        assert_eq!(Some(Step::Open(group, false)), tree_key(&rows, Some(group), "left"));
        assert_eq!(Some(Step::To(rows.last().unwrap().key)), tree_key(&rows, Some(group), "end"));
        assert_eq!(Some(Step::Use(child)), tree_key(&rows, Some(child), "enter"));
        assert_eq!(None, tree_key(&rows, Some(child), "a"));
    }
}
