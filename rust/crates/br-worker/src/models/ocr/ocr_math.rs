// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::collections::HashSet;

use crate::models::image_pipeline::RgbImage;
use crate::models::manifest::OcrRecSpec;
use crate::protocol::WorkerError;

/// Axis-aligned text box in image pixels with the detector's score.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub score: f32,
}

/// One CTC decode: text, mean probability of its characters and, per UTF-16 unit, the first and last
/// time step it covered.
#[derive(Debug, Clone, PartialEq)]
pub struct CtcResult {
    pub text: String,
    pub confidence: f32,
    pub step_start: Vec<i32>,
    pub step_end: Vec<i32>,
}

/// Pre- and post-processing of the PaddleOCR detector and recognisers. Pure: no model, testable
/// with synthetic tensors.
pub struct OcrMath;

/// 0.4.5: how the first recogniser's read of a box looks, which decides how hard the others try.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weakness {
    /// Good read: no other recogniser runs.
    None,
    /// Low confidence or no letters: only the recognisers that won recently retry it.
    Weak,
    /// Signs of a script the first recogniser does not read (letters from another script, too
    /// few characters for the box, Latin look-alikes, very low confidence, or nothing read from a
    /// wide box): every recogniser may be tried on it.
    Foreign,
}

/// 0.4.5: Unicode ranges per script recogniser name (as in the OCR manifest).
const SCRIPT_RANGES: &[(&str, &[(u32, u32)])] = &[
    ("el", &[(0x0370, 0x03FF), (0x1F00, 0x1FFF)]),
    ("cyrillic", &[(0x0400, 0x052F), (0x1C80, 0x1C8F), (0x2DE0, 0x2DFF), (0xA640, 0xA69F)]),
    ("arabic", &[(0x0600, 0x06FF), (0x0750, 0x077F), (0x08A0, 0x08FF), (0xFB50, 0xFDFF), (0xFE70, 0xFEFF)]),
    ("devanagari", &[(0x0900, 0x097F), (0xA8E0, 0xA8FF)]),
    ("ta", &[(0x0B80, 0x0BFF)]),
    ("te", &[(0x0C00, 0x0C7F)]),
    ("th", &[(0x0E00, 0x0E7F)]),
    ("korean", &[(0x1100, 0x11FF), (0x3130, 0x318F), (0xA960, 0xA97F), (0xAC00, 0xD7AF), (0xD7B0, 0xD7FF)]),
];

impl OcrMath {
    pub const DEFAULT_MAX_BOXES: usize = 3000;
    pub const REC_BUCKETS: [i32; 7] = [256, 512, 768, 1024, 1536, 2048, 3200];
    /// 0.4.6 M5b: recogniser widths on GPU/NPU (fixed shapes). Three shapes = `Graph::REC_LIVE`, so
    /// a compiled shape is never dropped and recompiled between reads.
    pub const REC_BUCKETS_ACCEL: [i32; 3] = [512, 1280, 3200];

    /// Detector input size: scaled down so its longer side is at most `max_side`, each side
    /// rounded to a multiple of 32 (at least 32).
    pub fn det_size(w: i32, h: i32, max_side: i32) -> (i32, i32) {
        let s = (max_side as f64 / w.max(h) as f64).min(1.0);
        let dw = ((w as f64 * s / 32.0).round() as i32 * 32).max(32);
        let dh = ((h as f64 * s / 32.0).round() as i32 * 32).max(32);
        (dw, dh)
    }

    /// 0.4.6 M5: detector canvases on GPU/NPU. Every screen fits one of two fixed shapes, so the
    /// two live detector shapes never recompile.
    pub const DET_CANVAS_LANDSCAPE: (i32, i32) = (1920, 1088);
    pub const DET_CANVAS_PORTRAIT: (i32, i32) = (1088, 1920);

    /// Canvas, scaled size inside it (top-left), for an image. Scale = min(cw/w, ch/h, 1.0); each side
    /// rounded to the nearest multiple of 32 as `det_size` does, at least 32, at most the canvas side.
    /// Portrait canvas when `h > w`.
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

    /// [`Self::bgr_tensor`] placed top-left in a `[1,3,canvas_h,canvas_w]` tensor; the rest is 0.0
    /// (after normalisation 0 equals the mean colour, as PaddleOCR pads).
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
            let src = 2 - c; // channel 0 = B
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

    /// Top-left `dw x dh` of a `canvas_w`-wide probability map, row by row (missing values read 0).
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

    /// `[1,3,H,W]` BGR tensor, `(x/255 - mean[c]) / std[c]`, `mean` and `std` in BGR order.
    pub fn bgr_tensor(img: &RgbImage, mean: &[f32], std: &[f32]) -> Result<Vec<f32>, WorkerError> {
        if mean.len() < 3 || std.len() < 3 {
            return Err(WorkerError::Internal(
                "ocr detector manifest needs 3-element mean and std".into(),
            ));
        }
        let plane = (img.width * img.height) as usize;
        let mut t = vec![0.0f32; 3 * plane];
        for c in 0..3 {
            let src = 2 - c; // channel 0 = B
            let scale = 1.0f32 / 255.0 / std[c];
            let bias = -mean[c] / std[c];
            for i in 0..plane {
                t[c * plane + i] = (img.rgb[i * 3 + src] as f32) * scale + bias;
            }
        }
        Ok(t)
    }

    /// DB post-processing with axis-aligned boxes: throws `WorkerError::OcrOverflow` when more than
    /// `max_boxes` boxes are found so the scan never stops part-way and leaves text unredacted (C17).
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

    pub fn rec_width(w: i32, h: i32, height: i32, max_width: i32) -> i32 {
        (((height as f64) * (w as f64) / h.max(1) as f64).ceil() as i32).clamp(8, max_width)
    }

    pub fn rec_bucket(width: i32) -> i32 {
        Self::rec_bucket_in(width, &Self::REC_BUCKETS)
    }

    /// Smallest bucket in `buckets` (ascending, not empty) that fits `width`; the last one when none does.
    pub fn rec_bucket_in(width: i32, buckets: &[i32]) -> i32 {
        for &b in buckets {
            if width <= b {
                return b;
            }
        }
        buckets[buckets.len() - 1]
    }

    /// Batch tensor `[batch,3,height,width]` (zero to the right / extra rows = mid grey after `2x-1`).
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

    /// Greedy CTC over `[steps, classes]` probabilities: argmax per step, repeats collapsed,
    /// blank (class 0) dropped. Tracks one step interval per UTF-16 code unit for C#/Contracts parity.
    pub fn ctc(probs: &[f32], steps: usize, classes: usize, table: &[String]) -> CtcResult {
        if classes == 0 {
            return CtcResult {
                text: String::new(),
                confidence: 0.0,
                step_start: Vec::new(),
                step_end: Vec::new(),
            };
        }
        let safe_steps = steps.min(probs.len() / classes);
        let mut text = String::new();
        let mut starts = Vec::new();
        let mut ends = Vec::new();
        let mut sum = 0.0f64;
        let mut kept = 0usize;
        let mut prev = 0usize;
        let mut last_units = 0usize;

        for t in 0..safe_steps {
            let row = &probs[t * classes..(t + 1) * classes];
            let mut best = 0usize;
            let mut bp = row[0];
            for (k, &val) in row.iter().enumerate().skip(1) {
                if val > bp {
                    bp = val;
                    best = k;
                }
            }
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
                sum += bp as f64;
                kept += 1;
            }
            prev = best;
        }
        CtcResult {
            text,
            confidence: if kept == 0 {
                0.0
            } else {
                (sum / kept as f64) as f32
            },
            step_start: starts,
            step_end: ends,
        }
    }

    /// Character boundaries in image pixels (`utf16_len + 1` values) with outer cuts pinned to box edges (C1).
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

    /// Class table: `""` (blank), dictionary entries, then `" "`.
    pub fn table(dict: &[String]) -> Vec<String> {
        let mut t = Vec::with_capacity(dict.len() + 2);
        t.push(String::new());
        t.extend_from_slice(dict);
        t.push(" ".to_string());
        t
    }

    /// 0.4.5: a box at least this many times wider than tall is judged by its character count.
    pub const COVERAGE_MIN_RATIO: f32 = 2.5;
    /// 0.4.5: fewest non-space characters per unit of width/height a correct read has (measured
    /// on rendered lines in 9 scripts: correct reads never go under 1.2; main on Russian keeps
    /// only punctuation, main on Korean one Han character).
    pub const COVERAGE_MIN_CHARS: f32 = 0.6;
    /// 0.4.5: below this confidence a read is weak (only recent winners retry it).
    pub const WEAK_BELOW: f32 = 0.85;
    /// 0.4.5: below this confidence a read of a box at least twice as wide as tall looks like
    /// another script (main reads Thai, Tamil, Telugu, Devanagari as Latin or Han garbage at 0.3-0.7).
    pub const FOREIGN_BELOW: f32 = 0.75;
    /// 0.4.5: a box with nothing read (or no letters) counts only from this width/height up.
    pub const EMPTY_MIN_RATIO: f32 = 1.5;

    /// 0.4.5: false when `text` has too few non-space characters for a `w` x `h` box: the
    /// recogniser dropped letters its dictionary lacks (main on Cyrillic keeps only the
    /// punctuation, at high confidence). Short boxes are not judged. Pure.
    pub fn coverage_ok(text: &str, w: i32, h: i32) -> bool {
        if w <= 0 || h <= 0 {
            return true;
        }
        let ratio = w as f32 / h as f32;
        if ratio < Self::COVERAGE_MIN_RATIO {
            return true;
        }
        text.chars().filter(|c| !c.is_whitespace()).count() as f32 >= ratio * Self::COVERAGE_MIN_CHARS
    }

    /// True when `text` holds at least one letter (any script). Pure.
    pub fn has_letters(text: &str) -> bool {
        text.chars().any(char::is_alphabetic)
    }

    fn script_of(c: char) -> Option<&'static str> {
        let u = c as u32;
        SCRIPT_RANGES
            .iter()
            .find(|(_, ranges)| ranges.iter().any(|&(a, b)| (a..=b).contains(&u)))
            .map(|(name, _)| *name)
    }

    /// 0.4.5: the script recogniser `text` points to, from the first character of a script the
    /// main recogniser does not cover. Pure.
    pub fn script_hint(text: &str) -> Option<&'static str> {
        text.chars().find_map(Self::script_of)
    }

    /// 0.4.5: true when a read from the recogniser `name` is in that recogniser's own script: at
    /// least 60% of its letters (and at least one). A script recogniser reading Latin, digits or
    /// another script is not trusted over the first recogniser. Names without a known script
    /// (the first recogniser, future ones) always pass. Pure.
    pub fn in_own_script(text: &str, name: &str) -> bool {
        if !SCRIPT_RANGES.iter().any(|(n, _)| *n == name) {
            return true;
        }
        // Sweep: Latin and Han letters are neutral ("Настройки Windows", Korean with Hanja),
        // but the own script must still be a good share of the whole line.
        let (mut letters, mut other, mut own) = (0usize, 0usize, 0usize);
        for c in text.chars().filter(|c| c.is_alphabetic()) {
            letters += 1;
            if Self::script_of(c) == Some(name) {
                own += 1;
            } else if !Self::is_latin_or_han(c) {
                other += 1;
            }
        }
        own > 0 && own * 10 >= (own + other) * 6 && own * 10 >= letters * 3
    }

    fn is_latin_or_han(c: char) -> bool {
        matches!(c as u32, 0x0041..=0x024F | 0x1E00..=0x1EFF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
    }

    /// 0.4.5: true when a word looks like Cyrillic read as Latin look-alikes ("MockBa",
    /// "Poccnn"): only look-alike letters, and an upper-case look-alike capital right after a
    /// lower-case letter. Real camel case ("JavaScript", "iPhone", "McDonald's") uses letters
    /// outside the set. A false alarm only costs a retry: the first recogniser keeps the box
    /// unless a script recogniser reads it in its own script with a better score. Pure.
    pub fn lookalike_suspect(text: &str) -> bool {
        const ALL: &str = "aceopxykntmhrbuBHKMTAEOPCX";
        const CAPS: &str = "BHKMTAEOPCX";
        let words: Vec<Vec<char>> = text
            .split(|c: char| !c.is_alphabetic())
            .map(|w| w.chars().collect::<Vec<char>>())
            .filter(|w| w.len() >= 2)
            .collect();
        let only_lookalike = |w: &Vec<char>| w.iter().all(|c| ALL.contains(*c));
        let camel = words.iter().any(|w| {
            w.len() >= 3 && only_lookalike(w) && w.windows(2).any(|p| p[0].is_lowercase() && CAPS.contains(p[1]))
        });
        // Sweep: the whole line must look like it ("eBay sale today" is English).
        camel && words.iter().filter(|w| only_lookalike(w)).count() * 10 >= words.len() * 7
    }

    /// 0.4.5: how weak the first recogniser's read (`text`, `confidence`, or none) of a `w` x `h`
    /// box is. Pure.
    pub fn weakness(read: Option<(&str, f32)>, w: i32, h: i32) -> Weakness {
        let ratio = if h > 0 { w as f32 / h as f32 } else { 0.0 };
        let (text, conf) = match read {
            Some((t, c)) if !t.trim().is_empty() => (t, c),
            _ => {
                return if ratio >= Self::EMPTY_MIN_RATIO { Weakness::Foreign } else { Weakness::None };
            }
        };
        if Self::script_hint(text).is_some() || Self::lookalike_suspect(text) || !Self::coverage_ok(text, w, h) {
            return Weakness::Foreign;
        }
        let letters = Self::has_letters(text);
        if letters && conf < Self::FOREIGN_BELOW && ratio >= 2.0 {
            return Weakness::Foreign;
        }
        // Sweep: a confident read of digits with enough characters ("2026-12-03", "300") is
        // left alone; recent script winners must not re-read numbers as letters.
        if conf < Self::WEAK_BELOW {
            return Weakness::Weak;
        }
        Weakness::None
    }

    /// 0.4.5: score of the first recogniser's read: `bonus` added when it is clean (letters, enough
    /// characters, no foreign-script or look-alike signs), halved when it lacks letters or
    /// characters, -1 for no read. Pure.
    pub fn main_score(read: Option<(&str, f32)>, w: i32, h: i32, bonus: f32) -> f32 {
        let Some((text, conf)) = read else {
            return -1.0;
        };
        // Sweep: digits count like letters (a correct "2026" must not lose half its score).
        let full = (Self::has_letters(text) || text.chars().any(|c| c.is_ascii_digit())) && Self::coverage_ok(text, w, h);
        if !full {
            conf * 0.5
        } else if Self::script_hint(text).is_none() && !Self::lookalike_suspect(text) {
            conf + bonus
        } else {
            conf
        }
    }

    /// 0.4.5: score of another recogniser's read, or None when it is not in that recogniser's
    /// script. Halved when it has too few characters for the box. Pure.
    pub fn alt_score(text: &str, conf: f32, name: &str, w: i32, h: i32) -> Option<f32> {
        if text.trim().is_empty() || !Self::in_own_script(text, name) {
            return None;
        }
        Some(if Self::coverage_ok(text, w, h) { conf } else { conf * 0.5 })
    }

    /// 0.4.5: the order the other recognisers retry a weak box in (indexes into `names`, which
    /// holds the recognisers after the first): the one `hint` names, then recent winners (most
    /// recent first), then the rest in manifest order rotated by `offset`; at most `cap`. The
    /// last slot always goes to the rotation (sweep: three recent winners must not shut out a
    /// script nobody hinted, such as Cyrillic, which main reads as punctuation). Pure.
    pub fn retry_order(
        names: &[String],
        hint: Option<&str>,
        recent: &[usize],
        offset: usize,
        cap: usize,
    ) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        if let Some(h) = hint
            && let Some(i) = names.iter().position(|n| n == h)
        {
            out.push(i);
        }
        for &i in recent {
            if out.len() + 1 >= cap {
                break;
            }
            if i < names.len() && !out.contains(&i) {
                out.push(i);
            }
        }
        let n = names.len();
        for k in 0..n {
            let i = (offset + k) % n;
            if !out.contains(&i) {
                out.push(i);
            }
        }
        out.truncate(cap);
        out
    }

    /// 0.4.5: every recogniser present, in reading order: the one with `replacesMain` (or else
    /// the first, "main") first, then those matching a base code of `languages`, then the rest.
    /// With `replacesMain` present, the first entry ("main") is left out.
    pub fn pick_recognisers(all: &[OcrRecSpec], languages: &[String]) -> Vec<OcrRecSpec> {
        let mut picked = Vec::new();
        if all.is_empty() {
            return picked;
        }
        let first = all.iter().position(|r| r.replaces_main).unwrap_or(0);
        picked.push(all[first].clone());
        let codes: HashSet<String> = languages
            .iter()
            .filter_map(|l| {
                let base = l.trim().to_ascii_lowercase();
                let head = base.split('-').next().unwrap_or("");
                if head.is_empty() {
                    None
                } else {
                    Some(head.to_string())
                }
            })
            .collect();
        let rest: Vec<&OcrRecSpec> = all
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != first && *i != 0)
            .map(|(_, r)| r)
            .collect();
        for r in &rest {
            if r.languages.iter().any(|lang| codes.contains(lang)) {
                picked.push((*r).clone());
            }
        }
        for r in rest {
            if !picked.iter().any(|p| p.name == r.name) {
                picked.push(r.clone());
            }
        }
        picked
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
