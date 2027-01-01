// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Selecting text right on a picture: where the characters stand, what the mouse is over, what is selected.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use br_contracts::text_places::TextPlaces;
use gpui::{Bounds, Pixels, Point, point, px, size};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Spot {
    pub line: usize,
    pub ch: usize,
}

struct PickLine {
    chars: Vec<char>,
    boxes: Vec<[f32; 2]>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    block: usize,
    rtl: bool,
}

pub struct TextPage {
    pub width: f32,
    pub height: f32,
    lines: Vec<PickLine>,
}

fn word_class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if !(c.is_alphanumeric() || c == '_') {
        1
    } else if matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff) {
        2
    } else {
        3
    }
}

impl TextPage {
    pub fn new(text: &str, places: &[u8]) -> Option<Self> {
        let p = TextPlaces::decode(places).filter(|p| p.width > 0 && p.height > 0)?;
        let mut lines = Vec::with_capacity(p.lines.len());
        let mut block = 0;
        let mut at = p.lines.into_iter();
        for raw in text.split('\n') {
            if raw.is_empty() {
                block += 1;
                continue;
            }
            let l = at.next()?;
            let chars: Vec<char> = raw.chars().collect();
            let (x, w) = (l.x as f32, l.w.max(1) as f32);
            let boxes: Vec<[f32; 2]> = if l.chars.len() == chars.len() {
                l.chars.iter().map(|c| [c[0].min(c[1]) as f32, c[0].max(c[1]) as f32]).collect()
            } else {
                let step = w / chars.len() as f32;
                (0..chars.len()).map(|i| [x + step * i as f32, x + step * (i + 1) as f32]).collect()
            };
            let rtl = boxes.first().zip(boxes.last()).is_some_and(|(a, b)| b[1] < a[0]);
            lines.push(PickLine { chars, boxes, x, y: l.y as f32, w, h: l.h.max(1) as f32, block, rtl });
        }
        (at.next().is_none() && !lines.is_empty())
            .then_some(Self { width: p.width as f32, height: p.height as f32, lines })
    }

    fn spot_in(&self, line: usize, x: f32) -> Spot {
        let l = &self.lines[line];
        let gap = |b: &[f32; 2]| (b[0] - x).max(x - b[1]).max(0.0);
        let near = (0..l.boxes.len()).min_by(|&a, &b| gap(&l.boxes[a]).total_cmp(&gap(&l.boxes[b]))).unwrap_or(0);
        let past = l.boxes.get(near).is_some_and(|b| (x > (b[0] + b[1]) / 2.0) != l.rtl);
        Spot { line, ch: near + usize::from(past) }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Spot> {
        let inside = |l: &PickLine| x >= l.x - l.h * 0.3 && x <= l.x + l.w + l.h * 0.3 && y >= l.y && y <= l.y + l.h;
        self.lines.iter().position(inside).map(|i| self.spot_in(i, x))
    }

    pub fn nearest(&self, x: f32, y: f32, block: usize) -> Option<Spot> {
        let far = |l: &PickLine| {
            let dy = (l.y - y).max(y - l.y - l.h).max(0.0);
            let dx = (l.x - x).max(x - l.x - l.w).max(0.0);
            dy * 1000.0 + dx
        };
        let i = (0..self.lines.len())
            .filter(|&i| self.lines[i].block == block)
            .min_by(|&a, &b| far(&self.lines[a]).total_cmp(&far(&self.lines[b])))?;
        Some(self.spot_in(i, x))
    }

    pub fn block_of(&self, s: Spot) -> usize {
        self.lines.get(s.line).map_or(0, |l| l.block)
    }

    pub fn word(&self, s: Spot) -> (Spot, Spot) {
        let c = &self.lines[s.line].chars;
        let at = s.ch.min(c.len().saturating_sub(1));
        let kind = c.get(at).map(|c| word_class(*c));
        let same = |i: &usize| c.get(*i).map(|c| word_class(*c)) == kind;
        let from = (0..at).rev().take_while(same).last().unwrap_or(at);
        let to = (at..c.len()).take_while(same).last().map_or(at, |i| i + 1);
        (Spot { line: s.line, ch: from }, Spot { line: s.line, ch: to })
    }

    pub fn line(&self, line: usize) -> (Spot, Spot) {
        (Spot { line, ch: 0 }, Spot { line, ch: self.lines[line].chars.len() })
    }

    pub fn block(&self, block: usize) -> Option<(Spot, Spot)> {
        let first = self.lines.iter().position(|l| l.block == block)?;
        let last = self.lines.iter().rposition(|l| l.block == block)?;
        Some((self.line(first).0, self.line(last).1))
    }

    pub fn all(&self) -> (Spot, Spot) {
        (self.line(0).0, self.line(self.lines.len() - 1).1)
    }

    fn parts(&self, (a, b): (Spot, Spot)) -> impl Iterator<Item = (&PickLine, usize, usize)> + '_ {
        (a.line..=b.line.min(self.lines.len() - 1)).filter_map(move |i| {
            let l = &self.lines[i];
            let from = if i == a.line { a.ch } else { 0 };
            let to = if i == b.line { b.ch.min(l.chars.len()) } else { l.chars.len() };
            (from < to).then_some((l, from, to))
        })
    }

    pub fn text(&self, range: (Spot, Spot)) -> String {
        let mut out = String::new();
        let mut block = None;
        for (l, from, to) in self.parts(range) {
            if let Some(b) = block {
                out.push_str(if b == l.block { "\r\n" } else { "\r\n\r\n" });
            }
            out.extend(&l.chars[from..to]);
            block = Some(l.block);
        }
        out
    }

    pub fn marks(&self, range: (Spot, Spot)) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        for (l, from, to) in self.parts(range) {
            let mut run: Option<[f32; 2]> = None;
            for b in &l.boxes[from..to] {
                run = match run {
                    Some(r) if b[0] <= r[1] + l.h && b[1] >= r[0] - l.h => Some([r[0].min(b[0]), r[1].max(b[1])]),
                    Some(r) => {
                        out.push([r[0], l.y, r[1] - r[0], l.h]);
                        Some(*b)
                    }
                    None => Some(*b),
                };
            }
            if let Some(r) = run {
                out.push([r[0], l.y, r[1] - r[0], l.h]);
            }
        }
        out
    }
}

#[derive(Default)]
struct Picked {
    page: Option<Rc<TextPage>>,
    from: Option<(Spot, Spot)>,
    to: Option<(Spot, Spot)>,
    unit: usize,
    dragging: bool,
    menu: Option<(Point<Pixels>, Option<usize>)>,
}

#[derive(Clone, Default)]
pub struct TextPick {
    inner: Rc<RefCell<Picked>>,
    at: Rc<Cell<Bounds<Pixels>>>,
}

impl TextPick {
    pub fn show(&self, page: Option<&Rc<TextPage>>) {
        let same = match (&self.inner.borrow().page, page) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            *self.inner.borrow_mut() = Picked { page: page.cloned(), ..Picked::default() };
        }
    }

    pub fn page(&self) -> Option<Rc<TextPage>> {
        self.inner.borrow().page.clone()
    }

    pub fn place(&self, area: Bounds<Pixels>) -> Bounds<Pixels> {
        let Some(page) = self.page() else {
            return area;
        };
        let (aw, ah) = (f32::from(area.size.width), f32::from(area.size.height));
        let k = (aw / page.width).min(ah / page.height);
        let (w, h) = (page.width * k, page.height * k);
        let left = area.origin.x + px((aw - w) / 2.0);
        let top = area.origin.y + px((ah - h) / 2.0);
        let b = Bounds { origin: point(left, top), size: size(px(w), px(h)) };
        self.at.set(b);
        b
    }

    fn on_page(&self, p: Point<Pixels>, page: &TextPage) -> (f32, f32) {
        let b = self.at.get();
        let k = page.width / f32::from(b.size.width).max(1.0);
        (f32::from(p.x - b.origin.x) * k, f32::from(p.y - b.origin.y) * k)
    }

    pub fn range(&self) -> Option<(Spot, Spot)> {
        let s = self.inner.borrow();
        let (a, b) = s.from.zip(s.to)?;
        let r = (a.0.min(b.0), a.1.max(b.1));
        (r.0 < r.1).then_some(r)
    }

    pub fn text(&self) -> Option<String> {
        let r = self.range()?;
        self.page().map(|p| p.text(r)).filter(|t| !t.is_empty())
    }

    pub fn clear(&self) -> bool {
        let had = self.range().is_some();
        let mut s = self.inner.borrow_mut();
        let menu = s.menu.take().is_some();
        (s.from, s.to, s.dragging) = (None, None, false);
        had || menu
    }

    pub fn select_all(&self) -> bool {
        self.select(self.page().map(|p| p.all()))
    }

    pub fn select_block(&self, block: usize) -> bool {
        self.select(self.page().and_then(|p| p.block(block)))
    }

    fn select(&self, r: Option<(Spot, Spot)>) -> bool {
        let mut s = self.inner.borrow_mut();
        if let Some(r) = r {
            (s.from, s.to) = (Some(r), Some(r));
        }
        r.is_some()
    }

    fn unit(page: &TextPage, s: Spot, clicks: usize) -> (Spot, Spot) {
        match clicks {
            0 | 1 => (s, s),
            2 => page.word(s),
            _ => page.line(s.line),
        }
    }

    pub fn press(&self, p: Point<Pixels>, clicks: usize, shift: bool) -> bool {
        let Some(page) = self.page() else {
            return false;
        };
        let (x, y) = self.on_page(p, &page);
        let mut s = self.inner.borrow_mut();
        if let Some(from) = s.from.filter(|_| shift) {
            s.to = page.nearest(x, y, page.block_of(from.0)).map(|n| (n, n));
            s.dragging = true;
            return true;
        }
        let had = s.from.is_some();
        let hit = page.hit(x, y).map(|h| {
            let at = if clicks > 1 && h.ch > 0 && page.lines[h.line].boxes.get(h.ch).is_none_or(|b| x < b[0] && !page.lines[h.line].rtl) {
                Spot { ch: h.ch - 1, ..h }
            } else {
                h
            };
            Self::unit(&page, at, clicks)
        });
        (s.from, s.to, s.unit, s.dragging) = (hit, hit, clicks, hit.is_some());
        had || hit.is_some()
    }

    pub fn drag(&self, p: Point<Pixels>) -> bool {
        let Some(page) = self.page() else {
            return false;
        };
        let (x, y) = self.on_page(p, &page);
        let mut s = self.inner.borrow_mut();
        let Some(from) = s.from.filter(|_| s.dragging) else {
            return false;
        };
        let to = page.nearest(x, y, page.block_of(from.0)).map(|n| Self::unit(&page, n, s.unit));
        let moved = to != s.to;
        s.to = to;
        moved
    }

    pub fn is_over_text(&self, p: Point<Pixels>) -> bool {
        let Some(page) = self.page() else {
            return false;
        };
        let (x, y) = self.on_page(p, &page);
        page.hit(x, y).is_some()
    }

    #[cfg(test)]
    pub fn picture_at(&self) -> Bounds<Pixels> {
        self.at.get()
    }

    pub fn release(&self) {
        self.inner.borrow_mut().dragging = false;
    }

    pub fn open_menu(&self, p: Point<Pixels>) {
        let block = self.page().and_then(|page| {
            let (x, y) = self.on_page(p, &page);
            page.hit(x, y).map(|s| page.block_of(s))
        });
        self.inner.borrow_mut().menu = Some((p, block));
    }

    pub fn menu(&self) -> Option<(Point<Pixels>, Option<usize>)> {
        self.inner.borrow().menu
    }

    pub fn close_menu(&self) {
        self.inner.borrow_mut().menu = None;
    }
}
