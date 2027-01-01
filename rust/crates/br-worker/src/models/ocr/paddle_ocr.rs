// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use br_contracts::OcrLine;

use crate::inference::{DeviceInfo, DeviceKind, HostTensor, IInferenceBackend, IInferenceSession};
use crate::models::image_pipeline::{ImagePipeline, RgbImage};
use crate::models::manifest::{ModelManifest, OcrDetSpec, OcrRecSpec};
use crate::models::ocr::{direction, icons, look_alikes};
use crate::models::ocr::ocr_math::{OcrMath, PartRead, TextBox};
use crate::protocol::WorkerError;

struct Recogniser {
    spec: OcrRecSpec,
    graph: Graph,
    table: Vec<String>,
}

struct Graph {
    backend: Arc<dyn IInferenceBackend>,
    device: DeviceInfo,
    path: PathBuf,
    input: String,
    cache_dir: Option<PathBuf>,
    dynamic: Option<Box<dyn IInferenceSession>>,
    by_shape: HashMap<String, Box<dyn IInferenceSession>>,
    lru: Vec<String>,
    max_live: usize,
}

impl Graph {
    pub const DET_LIVE: usize = 2;
    pub const REC_LIVE: usize = 3;

    fn new(
        backend: Arc<dyn IInferenceBackend>,
        device: DeviceInfo,
        path: PathBuf,
        input: String,
        cache_dir: Option<PathBuf>,
        per_shape: bool,
        max_live: usize,
    ) -> Result<Self, WorkerError> {
        let dynamic = if per_shape {
            None
        } else {
            Some(backend.load(&path, &device, cache_dir.as_deref(), None)?)
        };
        Ok(Self {
            backend,
            device,
            path,
            input,
            cache_dir,
            dynamic,
            by_shape: HashMap::new(),
            lru: Vec::new(),
            max_live: max_live.max(1),
        })
    }

    fn session(&mut self, shape: &[i64]) -> Result<&dyn IInferenceSession, WorkerError> {
        if let Some(ref s) = self.dynamic {
            return Ok(s.as_ref());
        }
        let key: String = shape
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join("x");
        if let Some(pos) = self.lru.iter().position(|k| *k == key) {
            let k = self.lru.remove(pos);
            self.lru.push(k);
        }
        if !self.by_shape.contains_key(&key) {
            while self.by_shape.len() >= self.max_live && !self.lru.is_empty() {
                let old = self.lru.remove(0);
                self.by_shape.remove(&old);
                crate::hosting::Log::debug(&format!(
                    "{} ocr: dropped compiled shape {old} (keeps {})",
                    self.device.label(),
                    self.max_live
                ));
            }
            let mut shapes = HashMap::new();
            shapes.insert(self.input.clone(), shape.to_vec());
            let sess = self.backend.load(
                &self.path,
                &self.device,
                self.cache_dir.as_deref(),
                Some(&shapes),
            )?;
            self.by_shape.insert(key.clone(), sess);
            self.lru.push(key.clone());
        }
        Ok(self.by_shape[&key].as_ref())
    }
}

pub struct PaddleOcr {
    det: OcrDetSpec,
    det_graph: Graph,
    rec: Recogniser,
    fixed_shapes: bool,
    pub device: DeviceInfo,
    per_shape: bool,
    pub ran: bool,
}

impl PaddleOcr {
    pub const BATCH: usize = 8;
    pub const WIDTH_STEP: i32 = 64;
    pub const MAX_WIDTH: i32 = 3200;

    pub fn new(
        backend: Arc<dyn IInferenceBackend>,
        device: DeviceInfo,
        manifest: &ModelManifest,
        rec_spec: &OcrRecSpec,
        cache_dir: Option<&Path>,
        fixed_shapes: Option<bool>,
    ) -> Result<Self, WorkerError> {
        let spec = manifest
            .ocr
            .as_ref()
            .ok_or_else(|| WorkerError::Internal("ocr manifest lacks ocr".into()))?;
        let det = spec.det.clone();
        let per_shape = device.kind != DeviceKind::Cpu;
        let fixed_shapes = fixed_shapes.unwrap_or(device.kind != DeviceKind::Cpu);
        let cache_pb = cache_dir.map(Path::to_path_buf);

        let det_graph = Graph::new(
            Arc::clone(&backend),
            device.clone(),
            manifest.path_of(&det.file),
            det.input.clone(),
            cache_pb.clone(),
            per_shape,
            Graph::DET_LIVE,
        )?;

        let dict = Self::load_dict(&manifest.path_of(&rec_spec.dict))
            .map_err(|e| WorkerError::Internal(format!("ocr dict {}: {e}", rec_spec.name)))?;
        let table = OcrMath::table(&dict);
        if rec_spec.classes > 0 && table.len() != rec_spec.classes as usize {
            return Err(WorkerError::Internal(format!(
                "ocr {}: dictionary gives {} classes, manifest {}",
                rec_spec.name,
                table.len(),
                rec_spec.classes
            )));
        }
        let graph = Graph::new(
            backend,
            device.clone(),
            manifest.path_of(&rec_spec.file),
            rec_spec.input.clone(),
            cache_pb,
            per_shape,
            Graph::REC_LIVE,
        )?;

        Ok(Self {
            det,
            det_graph,
            rec: Recogniser {
                spec: rec_spec.clone(),
                graph,
                table,
            },
            fixed_shapes,
            device,
            per_shape,
            ran: false,
        })
    }

    pub fn load_dict(path: &Path) -> std::io::Result<Vec<String>> {
        let raw = fs::read_to_string(path)?;
        let no_bom = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
        let norm = no_bom.replace("\r\n", "\n");
        let mut entries: Vec<String> = norm.split('\n').map(ToString::to_string).collect();
        while entries.last().is_some_and(String::is_empty) {
            entries.pop();
        }
        Ok(entries)
    }

    pub fn warm_up(&mut self) -> Result<(), WorkerError> {
        const W: i32 = 320;
        const H: i32 = 96;
        let mut rgb = vec![255u8; (W * H * 3) as usize];
        for y in 40..56 {
            for x in 20..300 {
                if (x / 6) % 2 == 0 {
                    let o = ((y * W + x) * 3) as usize;
                    rgb[o] = 20;
                    rgb[o + 1] = 20;
                    rgb[o + 2] = 20;
                }
            }
        }
        self.read(&RgbImage {
            width: W,
            height: H,
            rgb,
        })
        .map(|_| ())
    }

    pub fn all_finite(values: &[f32]) -> bool {
        values.iter().all(|v| v.is_finite())
    }

    pub fn read(&mut self, img: &RgbImage) -> Result<Vec<OcrLine>, WorkerError> {
        let (canvas, (dw, dh)) = if self.per_shape {
            let (c, sz) = OcrMath::det_canvas(img.width, img.height);
            (Some(c), sz)
        } else {
            (None, OcrMath::det_size(img.width, img.height, self.det.max_side))
        };
        let (tw, th) = canvas.unwrap_or((dw, dh));
        let sized = crate::ZeroOnDrop::new(ImagePipeline::resize(img, dw, dh, "bilinear"));
        let mut tensor = crate::ZeroOnDrop::new(match canvas {
            Some((cw, ch)) => {
                OcrMath::bgr_tensor_padded(&sized, cw, ch, &self.det.mean, &self.det.std)?
            }
            None => OcrMath::bgr_tensor(&sized, &self.det.mean, &self.det.std)?,
        });
        let det_shape = [1, 3, th as i64, tw as i64];
        let det_session = self.det_graph.session(&det_shape)?;
        let det_inputs = crate::ZeroOnDrop::new([HostTensor::f(
            self.det.input.clone(),
            std::mem::take(&mut *tensor),
            &det_shape,
        )]);
        let outp = det_session.run(&*det_inputs)?;
        let prob = outp
            .values()
            .next()
            .and_then(|t| t.floats.as_deref())
            .ok_or_else(|| WorkerError::DeviceFailed("ocr detector output missing".into()))?;
        let map_len = (tw * th) as usize;
        if prob.len() < map_len {
            return Err(WorkerError::DeviceFailed(
                "ocr detector output too small".into(),
            ));
        }
        if !Self::all_finite(&prob[..map_len]) {
            return Err(WorkerError::DeviceFailed(format!(
                "{} ocr detector output not finite",
                self.device.label()
            )));
        }
        let sub = canvas.map(|_| crate::ZeroOnDrop::new(OcrMath::crop_map(prob, tw, dw, dh)));
        let map: &[f32] = match &sub {
            Some(v) => v.as_slice(),
            None => prob,
        };
        let boxes = OcrMath::boxes(
            map,
            dw,
            dh,
            img.width,
            img.height,
            self.det.thresh,
            self.det.box_thresh,
            self.det.unclip,
            OcrMath::DEFAULT_MAX_BOXES,
        )?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }

        let mut crops = crate::ZeroOnDrop::new(Vec::with_capacity(boxes.len()));
        for b in &boxes {
            crops.push(ImagePipeline::crop(img, b.x, b.y, b.w, b.h)?);
        }
        let lines = recognise_with(
            &mut self.rec,
            &self.device,
            self.fixed_shapes,
            &crops,
            &boxes,
        )?;
        Ok(lines
            .into_iter()
            .flatten()
            .filter(|l| !l.text.trim().is_empty())
            .collect())
    }
}

struct Piece {
    crop: usize,
    part: usize,
    x: i32,
    w: i32,
}

fn line_of(text: String, confidence: f32, cuts: Vec<i32>, b: TextBox) -> OcrLine {
    let text = look_alikes::one_script(text);
    let (text, cuts, edges) = match direction::reading_order(&text) {
        None => (text, cuts, Vec::new()),
        Some(r) => {
            let mut at = 0usize;
            let seen: Vec<[i32; 2]> = text
                .chars()
                .map(|c| {
                    let from = at;
                    at += c.len_utf16();
                    [cuts.get(from).copied().unwrap_or(b.x), cuts.get(at).copied().unwrap_or(b.x + b.w)]
                })
                .collect();
            let edges = r.from.iter().map(|&i| seen[i]).collect();
            (r.text, Vec::new(), edges)
        }
    };
    OcrLine { text, x: b.x, y: b.y, w: b.w, h: b.h, confidence, cuts, edges, entities: None, icon_chars: 0 }
}

fn recognise_with(
    r: &mut Recogniser,
    device: &DeviceInfo,
    fixed_shapes: bool,
    crops: &[RgbImage],
    boxes: &[TextBox],
) -> Result<Vec<Option<OcrLine>>, WorkerError> {
    let height = r.spec.height;
    let mut result: Vec<Option<OcrLine>> = vec![None; crops.len()];
    let mut split: HashMap<usize, Vec<Option<PartRead>>> = HashMap::new();
    let mut order: Vec<Piece> = Vec::with_capacity(crops.len());
    let mut long: Vec<Piece> = Vec::new();
    for (i, c) in crops.iter().enumerate() {
        let parts = OcrMath::rec_parts(c.width, c.height, height, PaddleOcr::MAX_WIDTH);
        if parts.len() > 1 {
            split.insert(i, vec![None; parts.len()]);
            long.extend(parts.into_iter().enumerate().map(|(part, (x, w))| Piece { crop: i, part, x, w }));
        } else {
            order.push(Piece { crop: i, part: 0, x: 0, w: c.width });
        }
    }
    let by_ratio = |a: &Piece, b: &Piece| {
        let ra = a.w as f64 / crops[a.crop].height as f64;
        let rb = b.w as f64 / crops[b.crop].height as f64;
        ra.total_cmp(&rb)
    };
    order.sort_by(by_ratio);
    long.sort_by(by_ratio);
    let whole_end = order.len().next_multiple_of(PaddleOcr::BATCH).min(crops.len());
    order.extend(long);
    let (head, tail) = order.split_at(whole_end);

    let piece_width = |p: &Piece| OcrMath::rec_width(p.w, crops[p.crop].height, height, PaddleOcr::MAX_WIDTH);
    let mut batches: Vec<(&[Piece], i32, usize)> = Vec::new();
    for chunk in head.chunks(PaddleOcr::BATCH).chain(tail.chunks(PaddleOcr::BATCH)) {
        let is_part = |p: &Piece| split.contains_key(&p.crop);
        let max_w = if chunk.last().is_some_and(is_part) && !is_part(&chunk[0]) {
            PaddleOcr::MAX_WIDTH
        } else {
            chunk.iter().map(piece_width).max().unwrap_or(8)
        };
        if fixed_shapes {
            let width = OcrMath::rec_bucket_in(max_w, &OcrMath::REC_BUCKETS_ACCEL);
            let rows = OcrMath::rec_batch_accel(width, device.integrated == Some(true));
            batches.extend(chunk.chunks(rows).map(|c| (c, width, rows)));
        } else {
            let step = PaddleOcr::WIDTH_STEP;
            batches.push((chunk, PaddleOcr::MAX_WIDTH.min((max_w + step - 1) / step * step), chunk.len()));
        }
    }

    for (chunk, width, n) in batches {
        let widths: Vec<i32> = chunk.iter().map(piece_width).collect();
        let resized = crate::ZeroOnDrop::new(
            chunk
                .iter()
                .enumerate()
                .map(|(k, p)| {
                    let whole = &crops[p.crop];
                    let to = widths[k].min(width);
                    if p.w == whole.width {
                        return Ok(ImagePipeline::resize(whole, to, height, "bilinear"));
                    }
                    let part = crate::ZeroOnDrop::new(ImagePipeline::crop(whole, p.x, 0, p.w, whole.height)?);
                    Ok(ImagePipeline::resize(&part, to, height, "bilinear"))
                })
                .collect::<Result<Vec<RgbImage>, WorkerError>>()?,
        );
        let mut tensor =
            crate::ZeroOnDrop::new(OcrMath::rec_tensor(&resized, height, width, n)?);
        let rec_shape = [n as i64, 3, height as i64, width as i64];
        let rec_session = r.graph.session(&rec_shape)?;
        let rec_inputs = crate::ZeroOnDrop::new([HostTensor::f(
            r.spec.input.clone(),
            std::mem::take(&mut *tensor),
            &rec_shape,
        )]);
        rec_session.run_with(&*rec_inputs, &mut |shape, floats| {
            if shape.len() != 3 || shape[0] != n as i64 {
                return Err(WorkerError::DeviceFailed(
                    "ocr recogniser output shape".into(),
                ));
            }
            let steps = shape[1] as usize;
            let classes = shape[2] as usize;
            if classes != r.table.len() {
                return Err(WorkerError::DeviceFailed(format!(
                    "ocr {}: {classes} classes, dictionary {}",
                    r.spec.name,
                    r.table.len()
                )));
            }
            let row_elems = steps * classes;
            for (k, piece) in chunk.iter().enumerate() {
                let orig_idx = piece.crop;
                let start = k * row_elems;
                let probs = floats
                    .get(start..start + row_elems)
                    .ok_or_else(|| WorkerError::DeviceFailed("ocr recogniser output shape".into()))?;
                let mut ctc = OcrMath::ctc(probs, steps, classes, &r.table);
                if !ctc.confidence.is_finite() {
                    return Err(WorkerError::DeviceFailed(format!(
                        "{} ocr recogniser output not finite",
                        device.label()
                    )));
                }
                if ctc.text.is_empty() {
                    continue;
                }
                if let Some(parts) = split.get_mut(&orig_idx) {
                    parts[piece.part] =
                        Some(OcrMath::part_read(&ctc, steps, width, resized[k].width, piece.x, piece.w));
                    continue;
                }
                let b = boxes[orig_idx];
                let step = width as f32 / steps.max(1) as f32 * b.w as f32 / resized[k].width.max(1) as f32;
                OcrMath::add_lost_spaces(&mut ctc, step / b.h.max(1) as f32);
                let cuts = OcrMath::cuts(&ctc, steps, width, resized[k].width, b.x, b.w);
                let icon_chars = icons::joined(&ctc.text, &ctc.sure, &cuts, b.h);
                let line = line_of(ctc.text, ctc.confidence, cuts, b);
                let icon_chars = if line.edges.is_empty() { icon_chars } else { 0 };
                result[orig_idx] = Some(OcrLine { icon_chars, ..line });
            }
            Ok(())
        })?;
    }
    for (i, parts) in split {
        let parts: Vec<PartRead> = parts.into_iter().flatten().collect();
        let b = boxes[i];
        let (text, confidence, cuts) = OcrMath::join_parts(&parts, b.x, b.w, b.h);
        if !text.is_empty() {
            result[i] = Some(line_of(text, confidence, cuts, b));
        }
    }
    icons::mark_alone(&mut result);
    Ok(result)
}
