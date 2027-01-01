// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Order in which the text of a screen is shown, copied and saved: lines become blocks, blocks become columns, and the
//! column with the most text comes first. Redaction does not use this order.

use br_contracts::OcrLine;

pub struct TextBlocks;

#[derive(Clone)]
struct Area {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    lines: Vec<usize>,
}

impl Area {
    fn of(lines: &[OcrLine], i: usize) -> Self {
        let l = &lines[i];
        Self { left: l.x, top: l.y, right: l.x + l.w, bottom: l.y + l.h, lines: vec![i] }
    }

    fn join(&mut self, o: Self) {
        self.left = self.left.min(o.left);
        self.top = self.top.min(o.top);
        self.right = self.right.max(o.right);
        self.bottom = self.bottom.max(o.bottom);
        self.lines.extend(o.lines);
    }

    fn shared_width(&self, o: &Self) -> f64 {
        let shared = self.right.min(o.right) - self.left.max(o.left);
        f64::from(shared.max(0)) / f64::from((self.right - self.left).min(o.right - o.left).max(1))
    }
}

impl TextBlocks {
    const ROW_GAP: f64 = 1.6;
    const LINE_GAP: f64 = 0.9;
    const HEIGHT_RATIO: f64 = 1.45;
    const SAME_COLUMN: f64 = 0.5;
    const TABLE_ROWS: usize = 3;
    const TABLE_COLUMNS: usize = 3;
    const TABLE_MATCH: f64 = 0.7;
    const TABLE_CELL: usize = 28;

    pub fn order(lines: &[OcrLine]) -> Vec<Vec<usize>> {
        let tables = Self::tables(lines);
        let mut in_table = vec![false; lines.len()];
        for &i in tables.iter().flat_map(|t| &t.lines) {
            in_table[i] = true;
        }
        let rows = Self::rows(lines, &in_table);
        let mut blocks = Self::blocks(lines, rows);
        blocks.extend(tables);
        let mut columns = Self::columns(blocks);
        let amount = |c: &Vec<Area>| -> f64 {
            c.iter()
                .flat_map(|b| &b.lines)
                .map(|&i| f64::from(lines[i].w.max(1)) * f64::from(lines[i].h.max(1)))
                .sum()
        };
        columns.sort_by_key(|c| (c.iter().map(|b| b.left).min(), c.iter().map(|b| b.top).min()));
        if let Some(main) = (0..columns.len()).max_by(|&a, &b| amount(&columns[a]).total_cmp(&amount(&columns[b]))) {
            let total: f64 = columns.iter().map(amount).sum();
            if amount(&columns[main]) * 2.5 >= total {
                let c = columns.remove(main);
                columns.insert(0, c);
            }
        }
        columns.into_iter().flatten().map(|b| b.lines).collect()
    }

    fn middle(l: &OcrLine) -> f64 {
        f64::from(l.y) + f64::from(l.h) / 2.0
    }

    fn same_row(a: &OcrLine, b: &OcrLine) -> bool {
        (Self::middle(a) - Self::middle(b)).abs() <= f64::from(a.h.min(b.h)) * 0.4
    }

    fn rows(lines: &[OcrLine], in_table: &[bool]) -> Vec<Area> {
        let mut by_x: Vec<usize> = (0..lines.len()).filter(|&i| !in_table[i]).collect();
        by_x.sort_by_key(|&i| (lines[i].x, lines[i].y));
        let mut rows: Vec<Area> = Vec::new();
        for i in by_x {
            let l = &lines[i];
            let next = rows.iter_mut().find(|r| {
                let last = &lines[*r.lines.last().expect("a row has a line")];
                let gap = f64::from(l.x - (last.x + last.w));
                Self::same_row(last, l) && gap <= Self::ROW_GAP * f64::from(last.h.min(l.h)) && gap >= -f64::from(l.h)
            });
            let one = Area::of(lines, i);
            match next {
                Some(r) => r.join(one),
                None => rows.push(one),
            }
        }
        rows.sort_by_key(|r| (r.top, r.left));
        rows
    }

    fn blocks(lines: &[OcrLine], rows: Vec<Area>) -> Vec<Area> {
        let height = |a: &Area, last: bool| {
            let i = if last { a.lines.last() } else { a.lines.first() };
            f64::from(lines[*i.expect("an area has a line")].h.max(1))
        };
        let mut blocks: Vec<Area> = Vec::new();
        for r in rows {
            let h = height(&r, false);
            let above = blocks
                .iter_mut()
                .filter(|b| {
                    let bh = height(b, true);
                    let gap = f64::from(r.top - b.bottom);
                    bh.max(h) / bh.min(h) <= Self::HEIGHT_RATIO
                        && gap <= Self::LINE_GAP * bh.min(h)
                        && gap >= -0.5 * h
                        && b.shared_width(&r) >= Self::SAME_COLUMN
                })
                .max_by_key(|b| b.bottom);
            match above {
                Some(b) => b.join(r),
                None => blocks.push(r),
            }
        }
        blocks
    }

    fn columns(blocks: Vec<Area>) -> Vec<Vec<Area>> {
        let mut wide_first = blocks;
        wide_first.sort_by_key(|b| std::cmp::Reverse(b.lines.len()));
        let mut columns: Vec<(Area, Vec<Area>)> = Vec::new();
        for b in wide_first {
            let best = columns
                .iter_mut()
                .map(|c| (c.0.shared_width(&b), c))
                .filter(|(s, _)| *s >= Self::SAME_COLUMN)
                .max_by(|x, y| x.0.total_cmp(&y.0));
            match best {
                Some((_, c)) => {
                    if b.right - b.left <= (c.0.right - c.0.left) * 3 / 2 {
                        c.0.left = c.0.left.min(b.left);
                        c.0.right = c.0.right.max(b.right);
                    }
                    c.1.push(b);
                }
                None => columns.push((b.clone(), vec![b])),
            }
        }
        columns
            .into_iter()
            .map(|(_, mut c)| {
                c.sort_by_key(|b| (b.top, b.left));
                c
            })
            .collect()
    }

    fn strips(lines: &[OcrLine]) -> Vec<Vec<usize>> {
        let mut free: Vec<usize> = (0..lines.len()).collect();
        let mut strips = Vec::new();
        for edge in [|l: &OcrLine| l.x, |l: &OcrLine| l.x + l.w] {
            free.sort_by_key(|&i| edge(&lines[i]));
            let mut left = Vec::new();
            for group in free.chunk_by(|&a, &b| edge(&lines[b]) - edge(&lines[a]) <= lines[a].h.min(lines[b].h) / 3) {
                if group.len() >= Self::TABLE_ROWS {
                    strips.push(group.to_vec());
                } else {
                    left.extend_from_slice(group);
                }
            }
            free = left;
        }
        strips.sort_by_key(|s| s.iter().map(|&i| lines[i].x).min());
        strips
    }

    fn cell_row(a: &OcrLine, b: &OcrLine) -> bool {
        (Self::middle(a) - Self::middle(b)).abs() <= f64::from(a.h.min(b.h)) * 0.25
    }

    fn goes_on(lines: &[OcrLine], a: &[usize], b: &[usize]) -> bool {
        let mut sizes: Vec<usize> = b.iter().map(|&l| lines[l].text.chars().count()).collect();
        sizes.sort_unstable();
        let pairs = b.iter().filter(|&&y| a.iter().any(|&x| Self::cell_row(&lines[x], &lines[y]))).count();
        sizes[sizes.len() / 2] <= Self::TABLE_CELL && pairs as f64 >= Self::TABLE_MATCH * a.len().max(b.len()) as f64
    }

    fn tables(lines: &[OcrLine]) -> Vec<Area> {
        let mut tables = Vec::new();
        let mut cells: Vec<Vec<usize>> = Vec::new();
        let mut finish = |cells: &mut Vec<Vec<usize>>| {
            let done = std::mem::take(cells);
            if done.len() < Self::TABLE_COLUMNS {
                return;
            }
            let mut by_y: Vec<usize> = done.into_iter().flatten().collect();
            by_y.sort_by(|&x, &y| Self::middle(&lines[x]).total_cmp(&Self::middle(&lines[y])));
            let mut rows: Vec<Vec<usize>> = Vec::new();
            for l in by_y {
                match rows.last_mut().filter(|r| Self::same_row(&lines[r[0]], &lines[l])) {
                    Some(r) => r.push(l),
                    None => rows.push(vec![l]),
                }
            }
            for r in &mut rows {
                r.sort_by_key(|&l| lines[l].x);
            }
            let areas = rows.into_iter().flatten().map(|l| Area::of(lines, l));
            tables.extend(areas.reduce(|mut a, b| {
                a.join(b);
                a
            }));
        };
        for s in Self::strips(lines) {
            if cells.last().is_some_and(|c| !Self::goes_on(lines, c, &s)) {
                finish(&mut cells);
            }
            cells.push(s);
        }
        finish(&mut cells);
        tables
    }
}
