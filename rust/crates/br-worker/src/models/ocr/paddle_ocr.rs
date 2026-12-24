// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use br_contracts::OcrLine;

use crate::inference::{DeviceInfo, DeviceKind, HostTensor, IInferenceBackend, IInferenceSession};
use crate::models::image_pipeline::{ImagePipeline, RgbImage};
use crate::models::manifest::{ModelManifest, OcrDetSpec, OcrRecSpec};
use crate::models::ocr::ocr_math::{OcrMath, PartRead, TextBox, Weakness};
use crate::protocol::WorkerError;

struct Recogniser {
    spec: OcrRecSpec,
    graph: Option<Graph>,
    path: PathBuf,
    table: Vec<String>,
    last_used: Instant,
    broken: bool,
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

    fn count(&self) -> usize {
        if self.dynamic.is_some() {
            1
        } else {
            self.by_shape.len()
        }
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
    recs: Vec<Recogniser>,
    fixed_shapes: bool,
    pub device: DeviceInfo,
    backend: Arc<dyn IInferenceBackend>,
    cache_dir: Option<PathBuf>,
    per_shape: bool,
    recent: Vec<(usize, u64)>,
    reads: u64,
    explored: Vec<(i32, i32, i32, i32, u64)>,
}

impl PaddleOcr {
    pub const RETRY_BELOW: f32 = OcrMath::WEAK_BELOW;
    pub const MAIN_BONUS: f32 = 0.05;
    pub const RECENT_MAX: usize = 3;
    pub const RECENT_TTL: u64 = 60;
    pub const MAX_EXPLORE: usize = 3;
    pub const EXPLORE_TTL: u64 = 30;
    pub const EXPLORE_KEEP: usize = 64;
    pub const MAX_RETRY_BOXES: usize = 24;
    pub const BATCH: usize = 8;
    pub const WIDTH_STEP: i32 = 64;
    pub const MAX_WIDTH: i32 = 3200;

    pub fn new(
        backend: Arc<dyn IInferenceBackend>,
        device: DeviceInfo,
        manifest: &ModelManifest,
        recs_spec: &[OcrRecSpec],
        cache_dir: Option<&Path>,
        fixed_shapes: Option<bool>,
    ) -> Result<Self, WorkerError> {
        let spec = manifest
            .ocr
            .as_ref()
            .ok_or_else(|| WorkerError::Internal("ocr manifest lacks ocr".into()))?;
        let det = spec.det.clone();
        if recs_spec.is_empty() {
            return Err(WorkerError::Internal(
                "ocr manifest has no recogniser".into(),
            ));
        }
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

        let mut recs = Vec::with_capacity(recs_spec.len());
        for (i, r) in recs_spec.iter().enumerate() {
            let dict = Self::load_dict(&manifest.path_of(&r.dict))
                .map_err(|e| WorkerError::Internal(format!("ocr dict {}: {e}", r.name)))?;
            let table = OcrMath::table(&dict);
            if r.classes > 0 && table.len() != r.classes as usize {
                return Err(WorkerError::Internal(format!(
                    "ocr {}: dictionary gives {} classes, manifest {}",
                    r.name,
                    table.len(),
                    r.classes
                )));
            }
            let path = manifest.path_of(&r.file);
            let graph = if i == 0 {
                Some(Graph::new(
                    Arc::clone(&backend),
                    device.clone(),
                    path.clone(),
                    r.input.clone(),
                    cache_pb.clone(),
                    per_shape,
                    Graph::REC_LIVE,
                )?)
            } else {
                None
            };
            recs.push(Recogniser {
                spec: r.clone(),
                graph,
                path,
                table,
                last_used: Instant::now(),
                broken: false,
            });
        }

        Ok(Self {
            det,
            det_graph,
            recs,
            fixed_shapes,
            device,
            backend,
            cache_dir: cache_pb,
            per_shape,
            recent: Vec::new(),
            reads: 0,
            explored: Vec::new(),
        })
    }

    pub fn loaded_recognisers(&self) -> Vec<String> {
        self.recs
            .iter()
            .filter(|r| r.graph.is_some())
            .map(|r| r.spec.name.clone())
            .collect()
    }

    fn ensure_rec(&mut self, i: usize) -> bool {
        let r = &mut self.recs[i];
        if r.broken {
            return false;
        }
        r.last_used = Instant::now();
        if r.graph.is_some() {
            return true;
        }
        let started = Instant::now();
        match Graph::new(
            Arc::clone(&self.backend),
            self.device.clone(),
            r.path.clone(),
            r.spec.input.clone(),
            self.cache_dir.clone(),
            self.per_shape,
            Graph::REC_LIVE,
        ) {
            Ok(g) => {
                r.graph = Some(g);
                crate::hosting::Log::info(&format!(
                    "ocr: {} recogniser loaded, {} ms",
                    r.spec.name,
                    started.elapsed().as_millis()
                ));
                true
            }
            Err(e) => {
                r.broken = true;
                crate::hosting::Log::warn(&format!(
                    "ocr: {} recogniser failed to load, skipped: {}",
                    r.spec.name,
                    e.wire_message()
                ));
                false
            }
        }
    }

    pub fn recognisers(&self) -> Vec<String> {
        self.recs.iter().map(|r| r.spec.name.clone()).collect()
    }

    pub fn compiled_graphs(&self) -> usize {
        self.det_graph.count()
            + self
                .recs
                .iter()
                .filter_map(|r| r.graph.as_ref())
                .map(Graph::count)
                .sum::<usize>()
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
        self.read_with(
            &RgbImage {
                width: W,
                height: H,
                rgb,
            },
            false,
            None,
            None,
        )
        .map(|_| ())
    }

    pub fn all_finite(values: &[f32]) -> bool {
        values.iter().all(|v| v.is_finite())
    }

    pub fn read(&mut self, img: &RgbImage) -> Result<Vec<OcrLine>, WorkerError> {
        self.read_with(img, true, None, None)
    }

    pub fn read_with_limits(
        &mut self,
        img: &RgbImage,
        retry_boxes: Option<u32>,
        max_explore: Option<u32>,
    ) -> Result<Vec<OcrLine>, WorkerError> {
        self.read_with(img, true, retry_boxes, max_explore)
    }

    fn read_with(
        &mut self,
        img: &RgbImage,
        retry: bool,
        retry_boxes: Option<u32>,
        max_explore: Option<u32>,
    ) -> Result<Vec<OcrLine>, WorkerError> {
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
        let mut best = recognise_with(
            &mut self.recs[0],
            &self.device,
            self.fixed_shapes,
            &crops,
            &boxes,
        )?;
        if retry && self.recs.len() > 1 {
            let max_weak = retry_boxes
                .map(|v| v as usize)
                .unwrap_or(Self::MAX_RETRY_BOXES);
            let max_exp = max_explore
                .map(|v| v as usize)
                .unwrap_or(Self::MAX_EXPLORE);
            self.retry_weak(&mut best, &crops, &boxes, max_weak, max_exp)?;
        }
        Ok(best
            .into_iter()
            .flatten()
            .filter(|l| !l.text.trim().is_empty())
            .collect())
    }

    fn retry_weak(
        &mut self,
        best: &mut [Option<OcrLine>],
        crops: &[RgbImage],
        boxes: &[TextBox],
        max_retry_boxes: usize,
        max_explore: usize,
    ) -> Result<(), WorkerError> {
        self.reads = self.reads.wrapping_add(1);
        let reads = self.reads;
        self.explored.retain(|e| reads.wrapping_sub(e.4) < Self::EXPLORE_TTL);
        let recs = &self.recs;
        self.recent
            .retain(|&(r, at)| reads.wrapping_sub(at) < Self::RECENT_TTL && !recs[r + 1].broken);
        fn as_read(l: &Option<OcrLine>) -> Option<(&str, f32)> {
            l.as_ref().map(|x| (x.text.as_str(), x.confidence))
        }
        let mut score: Vec<f32> = best
            .iter()
            .zip(boxes)
            .map(|(l, b)| OcrMath::main_score(as_read(l), b.w, b.h, Self::MAIN_BONUS))
            .collect();
        let grades: Vec<Weakness> = best
            .iter()
            .zip(boxes)
            .map(|(l, b)| OcrMath::weakness(as_read(l), b.w, b.h))
            .collect();
        let mut weak: Vec<(usize, bool)> = Vec::new();
        for want in [Weakness::Foreign, Weakness::Weak] {
            for (i, g) in grades.iter().enumerate() {
                if *g == want && weak.len() < max_retry_boxes {
                    weak.push((i, want == Weakness::Foreign));
                }
            }
        }
        if weak.is_empty() {
            return Ok(());
        }
        let mut settled = vec![false; best.len()];
        for r in self.recent.iter().map(|e| e.0).collect::<Vec<usize>>() {
            let idx: Vec<usize> = weak.iter().map(|w| w.0).filter(|&i| !settled[i]).collect();
            if idx.is_empty() {
                break;
            }
            self.offer(r, &idx, best, &mut score, &mut settled, crops, boxes);
        }
        let n = self.recs.len() - 1;
        let names: Vec<String> = self.recs[1..].iter().map(|r| r.spec.name.clone()).collect();
        let mut explored_now = 0;
        while explored_now < max_explore {
            let rep = weak
                .iter()
                .filter(|(i, foreign)| *foreign && !settled[*i] && !self.was_explored(&boxes[*i]))
                .max_by_key(|(i, _)| boxes[*i].w)
                .map(|w| w.0);
            let Some(rep) = rep else {
                break;
            };
            explored_now += 1;
            let hint = best[rep].as_ref().and_then(|x| OcrMath::script_hint(&x.text));
            let mut win: Option<(usize, f32, OcrLine)> = None;
            for r in OcrMath::retry_order(&names, hint, &[], 0, n) {
                if self.recent.iter().any(|e| e.0 == r) {
                    continue;
                }
                let Some(alt) = self.run_rec(r, &[rep], crops, boxes) else {
                    continue;
                };
                let Some(a) = alt.into_iter().next().flatten() else {
                    continue;
                };
                let b = &boxes[rep];
                if let Some(s) = OcrMath::alt_score(&a.text, a.confidence, &names[r], b.w, b.h)
                    && s > score[rep]
                    && win.as_ref().is_none_or(|w| s > w.1)
                {
                    win = Some((r, s, a));
                }
            }
            match win {
                Some((r, s, a)) => {
                    score[rep] = s;
                    best[rep] = Some(a);
                    settled[rep] = true;
                    self.note_winner(r);
                    let idx: Vec<usize> = weak.iter().map(|w| w.0).filter(|&i| !settled[i]).collect();
                    if !idx.is_empty() {
                        self.offer(r, &idx, best, &mut score, &mut settled, crops, boxes);
                    }
                }
                None => {
                    let key = Self::explore_key(&boxes[rep]);
                    if self.explored.len() >= Self::EXPLORE_KEEP {
                        self.explored.remove(0);
                    }
                    self.explored.push((key.0, key.1, key.2, key.3, reads));
                    settled[rep] = true;
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn offer(
        &mut self,
        r: usize,
        idx: &[usize],
        best: &mut [Option<OcrLine>],
        score: &mut [f32],
        settled: &mut [bool],
        crops: &[RgbImage],
        boxes: &[TextBox],
    ) {
        let Some(alt) = self.run_rec(r, idx, crops, boxes) else {
            return;
        };
        let name = self.recs[r + 1].spec.name.clone();
        let mut won = false;
        for (k, &i) in idx.iter().enumerate() {
            let Some(a) = alt[k].as_ref() else {
                continue;
            };
            let b = &boxes[i];
            if let Some(s) = OcrMath::alt_score(&a.text, a.confidence, &name, b.w, b.h)
                && s > score[i]
            {
                score[i] = s;
                best[i] = Some(a.clone());
                won = true;
                if s >= OcrMath::WEAK_BELOW {
                    settled[i] = true;
                }
            }
        }
        if won {
            self.note_winner(r);
        }
    }

    fn run_rec(&mut self, r: usize, idx: &[usize], crops: &[RgbImage], boxes: &[TextBox]) -> Option<Vec<Option<OcrLine>>> {
        if !self.ensure_rec(r + 1) {
            return None;
        }
        let sub_crops = crate::ZeroOnDrop::new(idx.iter().map(|&i| crops[i].clone()).collect::<Vec<RgbImage>>());
        let sub_boxes: Vec<TextBox> = idx.iter().map(|&i| boxes[i]).collect();
        let device = self.device.clone();
        match recognise_with(&mut self.recs[r + 1], &device, self.fixed_shapes, &sub_crops, &sub_boxes) {
            Ok(a) => Some(a),
            Err(e) => {
                let rec = &mut self.recs[r + 1];
                rec.broken = true;
                rec.graph = None;
                crate::hosting::Log::warn(&format!(
                    "ocr: {} recogniser failed, skipped: {}",
                    rec.spec.name,
                    e.wire_message()
                ));
                None
            }
        }
    }

    fn note_winner(&mut self, r: usize) {
        self.recent.retain(|e| e.0 != r);
        self.recent.insert(0, (r, self.reads));
        self.recent.truncate(Self::RECENT_MAX);
    }

    fn explore_key(b: &TextBox) -> (i32, i32, i32, i32) {
        ((b.x + 8) / 16, (b.y + 8) / 16, (b.w + 8) / 16, (b.h + 8) / 16)
    }

    fn was_explored(&self, b: &TextBox) -> bool {
        let k = Self::explore_key(b);
        self.explored.iter().any(|e| (e.0, e.1, e.2, e.3) == k)
    }
}

struct Piece {
    crop: usize,
    part: usize,
    x: i32,
    w: i32,
}

fn recognise_with(
    r: &mut Recogniser,
    device: &DeviceInfo,
    fixed_shapes: bool,
    crops: &[RgbImage],
    boxes: &[TextBox],
) -> Result<Vec<Option<OcrLine>>, WorkerError> {
    let height = r.spec.height;
    let graph = r
        .graph
        .as_mut()
        .ok_or_else(|| WorkerError::Internal(format!("ocr {} not loaded", r.spec.name)))?;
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

    for chunk in head.chunks(PaddleOcr::BATCH).chain(tail.chunks(PaddleOcr::BATCH)) {
        let widths: Vec<i32> = chunk
            .iter()
            .map(|p| OcrMath::rec_width(p.w, crops[p.crop].height, height, PaddleOcr::MAX_WIDTH))
            .collect();
        let is_part = |p: &Piece| split.contains_key(&p.crop);
        let max_w = if chunk.last().is_some_and(is_part) && !is_part(&chunk[0]) {
            PaddleOcr::MAX_WIDTH
        } else {
            *widths.iter().max().unwrap_or(&8)
        };
        let width = if fixed_shapes {
            OcrMath::rec_bucket_in(max_w, &OcrMath::REC_BUCKETS_ACCEL)
        } else {
            PaddleOcr::MAX_WIDTH.min(((max_w + PaddleOcr::WIDTH_STEP - 1) / PaddleOcr::WIDTH_STEP) * PaddleOcr::WIDTH_STEP)
        };
        let n = if fixed_shapes {
            PaddleOcr::BATCH
        } else {
            chunk.len()
        };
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
        let rec_session = graph.session(&rec_shape)?;
        let rec_inputs = crate::ZeroOnDrop::new([HostTensor::f(
            r.spec.input.clone(),
            std::mem::take(&mut *tensor),
            &rec_shape,
        )]);
        let outp = rec_session.run(&*rec_inputs)?;
        let t = outp
            .values()
            .next()
            .ok_or_else(|| WorkerError::DeviceFailed("ocr recogniser output missing".into()))?;
        let floats = t
            .floats
            .as_deref()
            .ok_or_else(|| WorkerError::DeviceFailed("ocr recogniser output shape".into()))?;
        if t.shape.len() != 3 || t.shape[0] != n as i64 {
            return Err(WorkerError::DeviceFailed(
                "ocr recogniser output shape".into(),
            ));
        }
        let steps = t.shape[1] as usize;
        let classes = t.shape[2] as usize;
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
            if !PaddleOcr::all_finite(probs) {
                return Err(WorkerError::DeviceFailed(format!(
                    "{} ocr recogniser output not finite",
                    device.label()
                )));
            }
            let ctc = OcrMath::ctc(probs, steps, classes, &r.table);
            if ctc.text.is_empty() {
                continue;
            }
            if !ctc.confidence.is_finite() {
                return Err(WorkerError::DeviceFailed(format!(
                    "{} ocr recogniser output not finite",
                    device.label()
                )));
            }
            if let Some(parts) = split.get_mut(&orig_idx) {
                parts[piece.part] =
                    Some(OcrMath::part_read(&ctc, steps, width, resized[k].width, piece.x, piece.w));
                continue;
            }
            let b = boxes[orig_idx];
            let cuts = OcrMath::cuts(&ctc, steps, width, resized[k].width, b.x, b.w);
            result[orig_idx] = Some(OcrLine {
                text: ctc.text,
                x: b.x,
                y: b.y,
                w: b.w,
                h: b.h,
                confidence: ctc.confidence,
                cuts,
                entities: None,
            });
        }
    }
    for (i, parts) in split {
        let parts: Vec<PartRead> = parts.into_iter().flatten().collect();
        let b = boxes[i];
        let (text, confidence, cuts) = OcrMath::join_parts(&parts, b.x, b.w, b.h);
        if !text.is_empty() {
            result[i] = Some(OcrLine { text, x: b.x, y: b.y, w: b.w, h: b.h, confidence, cuts, entities: None });
        }
    }
    Ok(result)
}
