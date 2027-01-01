// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use crate::models::image_pipeline::RgbImage;
use crate::protocol::WorkerError;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub score: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CtcResult {
    pub text: String,
    pub confidence: f32,
    pub step_start: Vec<i32>,
    pub step_end: Vec<i32>,
    pub sure: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartRead {
    pub from: f64,
    pub to: f64,
    pub confidence: f32,
    pub glyphs: Vec<Glyph>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glyph {
    pub ch: char,
    pub start: f64,
    pub end: f64,
}

impl Glyph {
    fn centre(&self) -> f64 {
        (self.start + self.end) / 2.0
    }
}

pub struct OcrMath;

impl OcrMath {
    pub const DEFAULT_MAX_BOXES: usize = 3000;
    pub const REC_BUCKETS: [i32; 7] = [256, 512, 768, 1024, 1536, 2048, 3200];
    pub const REC_BUCKETS_ACCEL: [i32; 3] = [512, 1280, 3200];

    pub fn rec_batch_accel(width: i32, integrated: bool) -> usize {
        if integrated && width > Self::REC_BUCKETS_ACCEL[1] { 1 } else { super::paddle_ocr::PaddleOcr::BATCH }
    }

    pub fn det_size(w: i32, h: i32, max_side: i32) -> (i32, i32) {
        let s = (max_side as f64 / w.max(h) as f64).min(1.0);
        let dw = ((w as f64 * s / 32.0).round() as i32 * 32).max(32);
        let dh = ((h as f64 * s / 32.0).round() as i32 * 32).max(32);
        (dw, dh)
    }

    pub const DET_CANVAS_LANDSCAPE: (i32, i32) = (1920, 1088);
    pub const DET_CANVAS_PORTRAIT: (i32, i32) = (1088, 1920);

    pub fn det_canvas(w: i32, h: i32) -> ((i32, i32), (i32, i32)) {
        let (cw, ch) = if h > w {
            Self::DET_CANVAS_PORTRAIT
        } else {
            Self::DET_CANVAS_LANDSCAPE
        };
        let w = w.max(1);
        let h = h.max(1);
        let s = (cw as f64 / w as f64).min(ch as f64 / h as f64).min(1.0);
        let dw = ((w as f64 * s / 32.0).round() as i32 * 32).clamp(32, cw);
        let dh = ((h as f64 * s / 32.0).round() as i32 * 32).clamp(32, ch);
        ((cw, ch), (dw, dh))
    }

    pub fn bgr_tensor_padded(
        img: &RgbImage,
        canvas_w: i32,
        canvas_h: i32,
        mean: &[f32],
        std: &[f32],
    ) -> Result<Vec<f32>, WorkerError> {
        if mean.len() < 3 || std.len() < 3 {
            return Err(WorkerError::Internal(
                "ocr detector manifest needs 3-element mean and std".into(),
            ));
        }
        if img.width > canvas_w || img.height > canvas_h || canvas_w <= 0 || canvas_h <= 0 {
            return Err(WorkerError::Internal("ocr detector image larger than its canvas".into()));
        }
        let cw = canvas_w as usize;
        let plane = cw * canvas_h as usize;
        let iw = img.width as usize;
        let ih = img.height as usize;
        let mut t = vec![0.0f32; 3 * plane];
        for c in 0..3 {
            let src = 2 - c;
            let scale = 1.0f32 / 255.0 / std[c];
            let bias = -mean[c] / std[c];
            for y in 0..ih {
                let row = c * plane + y * cw;
                for x in 0..iw {
                    t[row + x] = (img.rgb[(y * iw + x) * 3 + src] as f32) * scale + bias;
                }
            }
        }
        Ok(t)
    }

    pub fn crop_map(prob: &[f32], canvas_w: i32, dw: i32, dh: i32) -> Vec<f32> {
        let cw = canvas_w.max(0) as usize;
        let dwu = dw.max(0).min(canvas_w.max(0)) as usize;
        let dhu = dh.max(0) as usize;
        let mut out = vec![0.0f32; dw.max(0) as usize * dhu];
        for y in 0..dhu {
            let start = y * cw;
            let Some(src) = prob.get(start..start + dwu) else {
                break;
            };
            let dst = y * dw.max(0) as usize;
            out[dst..dst + dwu].copy_from_slice(src);
        }
        out
    }

    pub fn bgr_tensor(img: &RgbImage, mean: &[f32], std: &[f32]) -> Result<Vec<f32>, WorkerError> {
        if mean.len() < 3 || std.len() < 3 {
            return Err(WorkerError::Internal(
                "ocr detector manifest needs 3-element mean and std".into(),
            ));
        }
        let plane = (img.width * img.height) as usize;
        let mut t = vec![0.0f32; 3 * plane];
        for c in 0..3 {
            let src = 2 - c;
            let scale = 1.0f32 / 255.0 / std[c];
            let bias = -mean[c] / std[c];
            for i in 0..plane {
                t[c * plane + i] = (img.rgb[i * 3 + src] as f32) * scale + bias;
            }
        }
        Ok(t)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn boxes(
        prob: &[f32],
        pw: i32,
        ph: i32,
        img_w: i32,
        img_h: i32,
        thresh: f32,
        box_thresh: f32,
        unclip: f32,
        max_boxes: usize,
    ) -> Result<Vec<TextBox>, WorkerError> {
        if pw <= 0 || ph <= 0 || prob.len() < (pw * ph) as usize {
            return Err(WorkerError::Internal("probability map too short".into()));
        }
        let pwu = pw as usize;
        let phu = ph as usize;
        let total = pwu * phu;
        let mut label = vec![0i32; total];
        let mut stack = Vec::new();
        let mut boxes = Vec::new();
        let sx = img_w as f64 / pw as f64;
        let sy = img_h as f64 / ph as f64;
        let mut next = 0i32;

        for start in 0..total {
            if label[start] != 0 || prob[start] <= thresh || prob[start].is_nan() {
                continue;
            }
            next += 1;
            let mut x0 = i32::MAX;
            let mut y0 = i32::MAX;
            let mut x1 = -1i32;
            let mut y1 = -1i32;
            label[start] = next;
            stack.push(start);

            while let Some(p) = stack.pop() {
                let x = (p % pwu) as i32;
                let y = (p / pwu) as i32;
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
                if x > 0 {
                    visit(p - 1, prob, &mut label, next, thresh, &mut stack);
                }
                if x + 1 < pw {
                    visit(p + 1, prob, &mut label, next, thresh, &mut stack);
                }
                if y > 0 {
                    visit(p - pwu, prob, &mut label, next, thresh, &mut stack);
                }
                if y + 1 < ph {
                    visit(p + pwu, prob, &mut label, next, thresh, &mut stack);
                }
            }

            let bw = x1 - x0 + 1;
            let bh = y1 - y0 + 1;
            if bw.min(bh) < 3 {
                continue;
            }
            let mut sum = 0.0f64;
            for y in y0..=y1 {
                for x in x0..=x1 {
                    sum += prob[(y as usize) * pwu + (x as usize)] as f64;
                }
            }
            let score = (sum / (bw * bh) as f64) as f32;
            if score < box_thresh {
                continue;
            }
            let d = (bw * bh) as f64 * (unclip as f64) / (2.0 * (bw + bh) as f64);
            let l = ((x0 as f64 - d) * sx).max(0.0);
            let t = ((y0 as f64 - d) * sy).max(0.0);
            let r = ((x1 as f64 + 1.0 + d) * sx).min(img_w as f64);
            let b = ((y1 as f64 + 1.0 + d) * sy).min(img_h as f64);
            let il = l.floor() as i32;
            let it = t.floor() as i32;
            let ir = r.ceil() as i32;
            let ib = b.ceil() as i32;
            if ir - il < 3 || ib - it < 3 {
                continue;
            }
            if boxes.len() >= max_boxes {
                return Err(WorkerError::OcrOverflow(format!(
                    "ocr found more than {max_boxes} text boxes"
                )));
            }
            boxes.push(TextBox {
                x: il,
                y: it,
                w: ir - il,
                h: ib - it,
                score,
            });
        }
        boxes.sort_by(|a, b| a.y.cmp(&b.y).then_with(|| a.x.cmp(&b.x)));
        Ok(boxes)
    }

    const PART_OVERLAP: i32 = 4;
    const SEAM_RUN: usize = 6;

    pub fn rec_parts(w: i32, h: i32, height: i32, max_width: i32) -> Vec<(i32, i32)> {
        let h = h.max(1);
        let room = (i64::from(max_width) * i64::from(h) / i64::from(height.max(1))) as i32;
        let lap = Self::PART_OVERLAP * h;
        if w <= room || room <= 2 * lap {
            return vec![(0, w)];
        }
        let n = (w - lap + room - lap - 1) / (room - lap);
        let part = (w + (n - 1) * lap + n - 1) / n;
        (0..n)
            .map(|i| ((i64::from(w - part) * i64::from(i) / i64::from(n - 1)) as i32, part))
            .collect()
    }

    pub fn part_read(r: &CtcResult, steps: usize, input_width: i32, content_width: i32, x: i32, w: i32) -> PartRead {
        let step = input_width as f64 / steps.max(1) as f64;
        let to_crop = w as f64 / content_width.max(1) as f64;
        let px = |at: i32| x as f64 + (at as f64 * step).min(content_width as f64) * to_crop;
        let mut unit = 0usize;
        let mut glyphs = Vec::new();
        for ch in r.text.chars() {
            if let (Some(&s), Some(&e)) = (r.step_start.get(unit), r.step_end.get(unit)) {
                glyphs.push(Glyph { ch, start: px(s), end: px(e + 1) });
            }
            unit += ch.len_utf16();
        }
        PartRead { from: x as f64, to: (x + w) as f64, confidence: r.confidence, glyphs }
    }

    fn seam(a: &[Glyph], b: &[Glyph], from: f64, to: f64, h: f64) -> Option<(usize, usize)> {
        let same = |i: usize, j: usize| a[i].ch == b[j].ch && (a[i].centre() - b[j].centre()).abs() <= h * 0.35;
        let inside = |g: &Glyph| (from..=to).contains(&g.centre());
        let mid = (from + to) / 2.0;
        let mut best: Option<((usize, f64), (usize, usize))> = None;
        for i in (0..a.len()).rev().take_while(|&i| a[i].centre() >= from).filter(|&i| inside(&a[i])) {
            for j in (0..b.len()).take_while(|&j| b[j].centre() <= to).filter(|&j| inside(&b[j]) && same(i, j)) {
                let back = (1..=i.min(j)).take_while(|&k| same(i - k, j - k)).count();
                let ahead = (1..(a.len() - i).min(b.len() - j)).take_while(|&k| same(i + k, j + k)).count();
                let run = (back + 1 + ahead).min(Self::SEAM_RUN);
                let off = (a[i].centre() - mid).abs() + (a[i].centre() - b[j].centre()).abs();
                if best.is_none_or(|((r, o), _)| run > r || (run == r && off < o)) {
                    best = Some(((run, off), (i, j)));
                }
            }
        }
        best.map(|b| b.1)
    }

    pub fn join_parts(parts: &[PartRead], crop_x: i32, crop_w: i32, h: i32) -> (String, f32, Vec<i32>) {
        let mut all: Vec<Glyph> = Vec::new();
        let mut covered = 0.0f64;
        let mut sum = 0.0f64;
        let mut read = 0usize;
        for p in parts {
            sum += p.confidence as f64 * p.glyphs.len() as f64;
            read += p.glyphs.len();
            if let Some((i, j)) = Self::seam(&all, &p.glyphs, p.from, covered, h as f64) {
                all.truncate(i + 1);
                all.extend_from_slice(&p.glyphs[j + 1..]);
            } else {
                let mid = (p.from + covered) / 2.0;
                all.retain(|g| g.centre() < mid);
                let mut next = p.glyphs.iter().filter(|g| g.centre() >= mid).peekable();
                if all.last().is_some_and(|g| g.ch == ' ') {
                    while next.next_if(|g| g.ch == ' ').is_some() {}
                } else if let (Some(a), Some(b)) = (all.last().copied(), next.peek())
                    && b.ch != ' '
                    && b.start - a.end > h as f64
                {
                    all.push(Glyph { ch: ' ', start: a.end, end: b.start });
                }
                all.extend(next);
            }
            covered = p.to;
        }
        let confidence = if read == 0 { 0.0 } else { (sum / read as f64) as f32 };
        let mut text = String::with_capacity(all.len());
        let mut cuts = Vec::with_capacity(all.len() + 1);
        let mut low = crop_x;
        let mut cut = |cuts: &mut Vec<i32>, at: f64| {
            low = low.max(crop_x + (at.round_ties_even() as i32).min(crop_w));
            cuts.push(low);
        };
        for (i, g) in all.iter().enumerate() {
            text.push(g.ch);
            cut(&mut cuts, if i == 0 { 0.0 } else { (all[i - 1].end + g.start) / 2.0 });
            if g.ch.len_utf16() > 1 {
                cut(&mut cuts, g.centre());
            }
        }
        cuts.push(crop_x + crop_w);
        (text, confidence, cuts)
    }

    pub fn rec_width(w: i32, h: i32, height: i32, max_width: i32) -> i32 {
        (((height as f64) * (w as f64) / h.max(1) as f64).ceil() as i32).clamp(8, max_width)
    }

    pub fn rec_bucket(width: i32) -> i32 {
        Self::rec_bucket_in(width, &Self::REC_BUCKETS)
    }

    pub fn rec_bucket_in(width: i32, buckets: &[i32]) -> i32 {
        for &b in buckets {
            if width <= b {
                return b;
            }
        }
        buckets[buckets.len() - 1]
    }

    pub fn rec_tensor(
        resized: &[RgbImage],
        height: i32,
        width: i32,
        batch: usize,
    ) -> Result<Vec<f32>, WorkerError> {
        let hu = height as usize;
        let wu = width as usize;
        let plane = hu * wu;
        let batch = batch.max(resized.len());
        let mut t = vec![0.0f32; batch * 3 * plane];
        for (n, img) in resized.iter().enumerate() {
            if img.height != height || img.width > width {
                return Err(WorkerError::Internal(
                    "crop not resized to the batch shape".into(),
                ));
            }
            let base_n = n * 3 * plane;
            let img_w = img.width as usize;
            for c in 0..3 {
                let src = 2 - c;
                for y in 0..hu {
                    for x in 0..img_w {
                        t[base_n + c * plane + y * wu + x] =
                            (img.rgb[(y * img_w + x) * 3 + src] as f32) / 127.5 - 1.0;
                    }
                }
            }
        }
        Ok(t)
    }

    fn peak(row: &[f32]) -> (usize, f32) {
        const LANES: usize = 16;
        const EXPONENT: u32 = 0x7F80_0000;
        let mut top = [f32::NEG_INFINITY; LANES];
        let mut bad = [0u32; LANES];
        let (blocks, rest) = row.as_chunks::<LANES>();
        for block in blocks.iter().map(|b| b.as_slice()).chain([rest]) {
            for ((top, bad), &v) in top.iter_mut().zip(&mut bad).zip(block) {
                *top = if v > *top { v } else { *top };
                *bad |= u32::from(v.to_bits() & EXPONENT == EXPONENT);
            }
        }
        if bad.iter().any(|&b| b != 0) {
            return (0, f32::NAN);
        }
        let top = top.into_iter().fold(f32::NEG_INFINITY, f32::max);
        (row.iter().position(|&v| v == top).unwrap_or(0), top)
    }

    pub fn ctc(probs: &[f32], steps: usize, classes: usize, table: &[String]) -> CtcResult {
        if classes == 0 {
            return CtcResult {
                text: String::new(),
                confidence: 0.0,
                step_start: Vec::new(),
                step_end: Vec::new(),
                sure: Vec::new(),
            };
        }
        let safe_steps = steps.min(probs.len() / classes);
        let mut text = String::new();
        let mut starts = Vec::new();
        let mut ends = Vec::new();
        let mut sure = Vec::new();
        let mut sum = 0.0f64;
        let mut kept = 0usize;
        let mut prev = 0usize;
        let mut last_units = 0usize;
        let mut finite = true;

        for t in 0..safe_steps {
            let row = &probs[t * classes..(t + 1) * classes];
            let (best, bp) = Self::peak(row);
            finite &= bp.is_finite();
            if best != 0 && best == prev && last_units > 0 {
                let len = ends.len();
                let from = len.saturating_sub(last_units);
                ends[from..len].fill(t as i32);
            } else if best != 0 && best < table.len() {
                let s = &table[best];
                let units = s.encode_utf16().count();
                for _ in 0..units {
                    starts.push(t as i32);
                    ends.push(t as i32);
                }
                last_units = units;
                text.push_str(s);
                sure.extend(s.chars().map(|_| bp));
                sum += bp as f64;
                kept += 1;
            }
            prev = best;
        }
        CtcResult {
            text,
            confidence: if !finite {
                f32::NAN
            } else if kept == 0 {
                0.0
            } else {
                (sum / kept as f64) as f32
            },
            step_start: starts,
            step_end: ends,
            sure,
        }
    }

    pub fn add_lost_spaces(r: &mut CtcResult, step_in_heights: f32) {
        let units: Vec<u16> = r.text.encode_utf16().collect();
        let chars: Vec<char> = r.text.chars().collect();
        if units.len() != chars.len() || r.step_start.len() != chars.len() || r.sure.len() != chars.len() {
            return;
        }
        let gaps: Vec<f32> =
            (1..chars.len()).map(|i| (r.step_start[i] - r.step_end[i - 1]) as f32 * step_in_heights).collect();
        let mut usual: Vec<f32> = (1..chars.len())
            .filter(|&i| chars[i - 1].is_alphanumeric() && chars[i].is_alphanumeric())
            .map(|i| gaps[i - 1])
            .collect();
        if usual.len() < 4 {
            return;
        }
        usual.sort_by(f32::total_cmp);
        let usual = usual[usual.len() / 2];
        for i in (1..chars.len()).rev() {
            let wide = gaps[i - 1] >= 0.5 && gaps[i - 1] >= usual * 2.0;
            if wide && chars[i - 1].is_lowercase() && chars[i].is_uppercase() {
                let mid = (r.step_end[i - 1] + r.step_start[i]) / 2;
                let at = r.text.char_indices().nth(i).map_or(r.text.len(), |(b, _)| b);
                r.text.insert(at, ' ');
                r.step_start.insert(i, mid);
                r.step_end.insert(i, mid);
                r.sure.insert(i, 1.0);
            }
        }
    }

    pub fn cuts(
        r: &CtcResult,
        steps: usize,
        input_width: i32,
        content_width: i32,
        crop_x: i32,
        crop_w: i32,
    ) -> Vec<i32> {
        let n = r.text.encode_utf16().count();
        let mut cuts = vec![0i32; n + 1];
        if n == 0 {
            cuts[0] = crop_x;
            return cuts;
        }
        if steps == 0 || r.step_start.len() < n || r.step_end.len() < n {
            for (i, slot) in cuts.iter_mut().enumerate() {
                *slot = crop_x + ((crop_w as i64 * i as i64) / n as i64) as i32;
            }
            return cuts;
        }
        let step = input_width as f64 / steps as f64;
        let to_crop = crop_w as f64 / content_width.max(1) as f64;
        let px = |input_x: f64| -> i32 {
            crop_x + (input_x.clamp(0.0, content_width as f64) * to_crop).round_ties_even() as i32
        };
        cuts[0] = crop_x;
        for (i, slot) in cuts[1..n].iter_mut().enumerate() {
            *slot = px(((r.step_end[i] + 1 + r.step_start[i + 1]) as f64) * step / 2.0);
        }
        cuts[n] = crop_x + crop_w;
        let mut prev = cuts[0];
        for slot in &mut cuts[1..] {
            if *slot < prev {
                *slot = prev;
            }
            prev = *slot;
        }
        cuts
    }

    pub fn table(dict: &[String]) -> Vec<String> {
        let mut t = Vec::with_capacity(dict.len() + 2);
        t.push(String::new());
        t.extend_from_slice(dict);
        t.push(" ".to_string());
        t
    }
}

fn visit(
    q: usize,
    prob: &[f32],
    label: &mut [i32],
    id: i32,
    thresh: f32,
    stack: &mut Vec<usize>,
) {
    if label[q] != 0 || prob[q] <= thresh || prob[q].is_nan() {
        return;
    }
    label[q] = id;
    stack.push(q);
}
