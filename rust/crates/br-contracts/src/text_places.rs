// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Where each line of a saved text stands on its picture, so that text can be selected right there. Holds places only,
//! never text: line N belongs to the Nth line of the saved text that is not empty.

const VERSION: u8 = 1;
const MAX_LINES: usize = 20_000;
const MAX_CHARS: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinePlace {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub chars: Vec<[i32; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextPlaces {
    pub width: i32,
    pub height: i32,
    pub lines: Vec<LinePlace>,
}

fn put(out: &mut Vec<u8>, v: i32) {
    let mut z = ((v << 1) ^ (v >> 31)) as u32;
    while z >= 0x80 {
        out.push(z as u8 | 0x80);
        z >>= 7;
    }
    out.push(z as u8);
}

fn take(b: &mut &[u8]) -> Option<i32> {
    let mut z = 0u32;
    for shift in (0..35).step_by(7) {
        let (&first, rest) = b.split_first()?;
        *b = rest;
        z |= u32::from(first & 0x7f).checked_shl(shift)?;
        if first < 0x80 {
            return Some((z >> 1) as i32 ^ -((z & 1) as i32));
        }
    }
    None
}

impl TextPlaces {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![VERSION];
        put(&mut out, self.width);
        put(&mut out, self.height);
        let (mut px, mut py) = (0i32, 0i32);
        for l in &self.lines {
            for v in [l.x.wrapping_sub(px), l.y.wrapping_sub(py), l.w, l.h] {
                put(&mut out, v);
            }
            (px, py) = (l.x, l.y);
            let joined = l.chars.windows(2).all(|p| p[0][1] == p[1][0]);
            put(&mut out, if joined { l.chars.len() as i32 } else { -(l.chars.len() as i32) });
            let mut at = l.x;
            for (i, c) in l.chars.iter().enumerate() {
                if !joined || i == 0 {
                    put(&mut out, c[0].wrapping_sub(at));
                }
                put(&mut out, c[1].wrapping_sub(c[0]));
                at = c[1];
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&version, mut b) = bytes.split_first()?;
        if version != VERSION {
            return None;
        }
        let b = &mut b;
        let mut out = Self { width: take(b)?, height: take(b)?, lines: Vec::new() };
        let (mut px, mut py) = (0i32, 0i32);
        while !b.is_empty() && out.lines.len() < MAX_LINES {
            let (x, y) = (px.wrapping_add(take(b)?), py.wrapping_add(take(b)?));
            (px, py) = (x, y);
            let (w, h) = (take(b)?, take(b)?);
            let n = take(b)?;
            let joined = n >= 0;
            let n = n.unsigned_abs() as usize;
            if n > MAX_CHARS || n > b.len() {
                return None;
            }
            let mut chars = Vec::with_capacity(n);
            let mut at = x;
            for i in 0..n {
                if !joined || i == 0 {
                    at = at.wrapping_add(take(b)?);
                }
                let right = at.wrapping_add(take(b)?);
                chars.push([at, right]);
                at = right;
            }
            out.lines.push(LinePlace { x, y, w, h, chars });
        }
        Some(out)
    }
}
