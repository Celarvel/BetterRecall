// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use br_contracts::OcrLine;

use crate::inference::{DeviceInfo, DeviceKind, HostTensor, IInferenceBackend, IInferenceSession};
use crate::models::image_pipeline::{ImagePipeline, RgbImage};
use crate::models::manifest::{ModelManifest, OcrDetSpec, OcrRecSpec};
use crate::models::ocr::ocr_math::{OcrMath, TextBox, Weakness};
use crate::protocol::WorkerError;

struct Recogniser {
    spec: OcrRecSpec,
    /// 0.4.5: loaded on first use for the recognisers after the first, and freed after
    /// [`PaddleOcr::IDLE_UNLOAD`] unused, so all 10 can be installed without holding 10 sessions.
    graph: Option<Graph>,
    path: PathBuf,
    table: Vec<String>,
    last_used: Instant,
    /// Loading failed on this device: skipped from then on.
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
    /// hf2: shape keys, least recently used first; at most `max_live` compiled shapes stay.
    lru: Vec<String>,
    max_live: usize,
}

impl Graph {
    /// hf2: compiled static shapes kept per graph on GPU/NPU. Each one holds its own device
    /// buffers in system memory (0.3-2 GB on an iGPU at a 1920 px detector); with up to 48 the
    /// worker reached 8.3 GB. Older shapes are dropped and recompile from the disk cache.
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

/// 0.4.5: backend and device for the recognisers after the first.
struct ScriptExec {
    backend: Arc<dyn IInferenceBackend>,
    device: DeviceInfo,
    cache_dir: Option<PathBuf>,
}

/// PaddleOCR on one device: DB detector + main recogniser + optional language fallback recognisers.
pub struct PaddleOcr {
    det: OcrDetSpec,
    det_graph: Graph,
    recs: Vec<Recogniser>,
    fixed_shapes: bool,
    pub device: DeviceInfo,
    backend: Arc<dyn IInferenceBackend>,
    cache_dir: Option<PathBuf>,
    per_shape: bool,
    /// 0.4.5: indexes (into `recs[1..]`) of the recognisers that last won a retry, newest first,
    /// with the read number of their last win (dropped after [`Self::RECENT_TTL`] reads).
    recent: Vec<(usize, u64)>,
    /// 0.4.5: reads so far (for the explore memory).
    reads: u64,
    /// 0.4.5: where the recognisers after the first run when not on the main device (CPU when
    /// main runs on an NPU or GPU): a script recogniser read a few times a day must not compile
    /// for every width bucket on an NPU (6 s each, measured).
    script_exec: Option<ScriptExec>,
    /// 0.4.5: boxes explored without a winner: (x, y, width, height in 16 px steps, read number).
    explored: Vec<(i32, i32, i32, i32, u64)>,
}

impl PaddleOcr {
    pub const RETRY_BELOW: f32 = OcrMath::WEAK_BELOW;
    pub const MAIN_BONUS: f32 = 0.05;
    /// 0.4.5: recent winners kept; they retry every weak box.
    pub const RECENT_MAX: usize = 3;
    /// 0.4.5 sweep: reads after its last win a recogniser stays a recent winner.
    pub const RECENT_TTL: u64 = 60;
    /// 0.4.5: most foreign-looking boxes read by every recogniser per read.
    pub const MAX_EXPLORE: usize = 3;
    /// 0.4.5: reads before a box explored without a winner is explored again.
    pub const EXPLORE_TTL: u64 = 30;
    /// 0.4.5: boxes remembered as explored without a winner.
    pub const EXPLORE_KEEP: usize = 64;
    /// 0.4.5: a recogniser after the first is freed when unused this long.
    pub const IDLE_UNLOAD: Duration = Duration::from_secs(600);
    /// 0.4.5 sweep: most weak boxes retried per read (icons and noise would otherwise keep
    /// every script recogniser busy and loaded).
    pub const MAX_RETRY_BOXES: usize = 24;
    pub const BATCH: usize = 8;
    pub const WIDTH_STEP: i32 = 64;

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
        // 0.4.5: one static session per padded input shape on the GPU too (compiled on first
        // use and cached); dynamic shapes took OpenVINO GPU's slow path.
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
            script_exec: None,
        })
    }

    /// 0.4.5: runs the recognisers after the first on `device` (dynamic shapes) instead of the
    /// main device. Call before the first read.
    pub fn run_scripts_on(&mut self, backend: Arc<dyn IInferenceBackend>, device: DeviceInfo, cache_dir: Option<&Path>) {
        self.script_exec = Some(ScriptExec { backend, device, cache_dir: cache_dir.map(Path::to_path_buf) });
    }

    /// The device the recognisers after the first run on.
    pub fn script_device(&self) -> &DeviceInfo {
        self.script_exec.as_ref().map_or(&self.device, |s| &s.device)
    }

    /// Names of the recognisers loaded now (the first always; the others after first use).
    pub fn loaded_recognisers(&self) -> Vec<String> {
        self.recs
            .iter()
            .filter(|r| r.graph.is_some())
            .map(|r| r.spec.name.clone())
            .collect()
    }

    /// Frees the recognisers after the first unused for `idle` (0.4.5).
    pub fn unload_idle(&mut self, idle: Duration) {
        for r in self.recs.iter_mut().skip(1) {
            if r.graph.is_some() && r.last_used.elapsed() >= idle {
                r.graph = None;
                crate::hosting::Log::info(&format!("ocr: {} recogniser freed (unused)", r.spec.name));
            }
        }
    }

    /// Loads recogniser `i` if needed; false when it cannot load on this device (then skipped).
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
        let (backend, device, cache, per_shape) = match &self.script_exec {
            Some(s) if i > 0 => (Arc::clone(&s.backend), s.device.clone(), s.cache_dir.clone(), s.device.kind == DeviceKind::Npu),
            _ => (Arc::clone(&self.backend), self.device.clone(), self.cache_dir.clone(), self.per_shape),
        };
        match Graph::new(backend, device, r.path.clone(), r.spec.input.clone(), cache, per_shape, Graph::REC_LIVE) {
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

    /// Dictionary file: one entry per line, UTF-8 (strips UTF-8 BOM, accepts CRLF, and drops
    /// trailing empty lines because shipped dictionaries may end with a newline).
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

    /// One read of a small synthetic frame (dark bars on white).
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
            None,
        )
        .map(|_| ())
    }

    pub fn all_finite(values: &[f32]) -> bool {
        values.iter().all(|v| v.is_finite())
    }

    pub fn read(&mut self, img: &RgbImage) -> Result<Vec<OcrLine>, WorkerError> {
        self.read_with(img, true, None, None, None)
    }

    pub fn read_with_limits(
        &mut self,
        img: &RgbImage,
        retry_boxes: Option<u32>,
        max_explore: Option<u32>,
        recogniser_unload_s: Option<u64>,
    ) -> Result<Vec<OcrLine>, WorkerError> {
        self.read_with(img, true, retry_boxes, max_explore, recogniser_unload_s)
    }

    fn read_with(
        &mut self,
        img: &RgbImage,
        retry: bool,
        retry_boxes: Option<u32>,
        max_explore: Option<u32>,
        recogniser_unload_s: Option<u64>,
    ) -> Result<Vec<OcrLine>, WorkerError> {
        match recogniser_unload_s {
            Some(0) => {}
            Some(s) => self.unload_idle(Duration::from_secs(s)),
            None => self.unload_idle(Self::IDLE_UNLOAD),
        }
        // E2: zeroize detector resize, input tensor, text-line crops and retry crops on drop.
        // 0.4.6 M5: on GPU/NPU the scaled image sits top-left in one of two fixed canvases, so every
        // screen size runs on the same 2 compiled detector shapes. CPU keeps dynamic shapes.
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
        // Whole map checked: an FP16 overflow anywhere must fail rather than hide unredacted text (C12).
        if !Self::all_finite(&prob[..map_len]) {
            return Err(WorkerError::DeviceFailed(format!(
                "{} ocr detector output not finite",
                self.device.label()
            )));
        }
        // 0.4.6 M5: the image part of a canvas map, contiguous `dw x dh` (E2: zeroized on drop).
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

    /// 0.4.5: retries the boxes the first recogniser read weakly ([`OcrMath::weakness`]).
    ///
    /// 1. The recognisers that won recently read every weak box, one batch each.
    /// 2. A foreign-looking box still unsettled is read by every other recogniser (script hint
    ///    first); the best read in its own script that beats the first recogniser wins, and the
    ///    winner then reads the other unsettled boxes in one batch. At most
    ///    [`Self::MAX_EXPLORE`] boxes are explored per read, and a box explored without a winner
    ///    is not explored again for [`Self::EXPLORE_TTL`] reads.
    ///
    /// A read replaces the first recogniser's only when it is in the other recogniser's own
    /// script and scores higher ([`OcrMath::alt_score`] against [`OcrMath::main_score`]).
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

    /// Reads boxes `idx` with recogniser `r` (index into `recs[1..]`) and keeps each read that is
    /// in its own script and beats the box's score; a box is settled once its kept read is
    /// confident and covers the box.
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

    /// Runs recogniser `r` (index into `recs[1..]`) on boxes `idx`; None when it cannot load or
    /// fails (sweep: one broken script recogniser must not fail the read or move OCR off its
    /// device; it is skipped from then on).
    fn run_rec(&mut self, r: usize, idx: &[usize], crops: &[RgbImage], boxes: &[TextBox]) -> Option<Vec<Option<OcrLine>>> {
        if !self.ensure_rec(r + 1) {
            return None;
        }
        let sub_crops = crate::ZeroOnDrop::new(idx.iter().map(|&i| crops[i].clone()).collect::<Vec<RgbImage>>());
        let sub_boxes: Vec<TextBox> = idx.iter().map(|&i| boxes[i]).collect();
        let (device, fixed) = match &self.script_exec {
            Some(s) => (s.device.clone(), s.device.kind != DeviceKind::Cpu),
            None => (self.device.clone(), self.fixed_shapes),
        };
        match recognise_with(&mut self.recs[r + 1], &device, fixed, &sub_crops, &sub_boxes) {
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

    /// Box identity for the explore memory: where the box is and its size, in 16 px steps
    /// (sweep: the first read's text changes from read to read on noisy boxes, so it is not
    /// part of the key).
    fn explore_key(b: &TextBox) -> (i32, i32, i32, i32) {
        ((b.x + 8) / 16, (b.y + 8) / 16, (b.w + 8) / 16, (b.h + 8) / 16)
    }

    fn was_explored(&self, b: &TextBox) -> bool {
        let k = Self::explore_key(b);
        self.explored.iter().any(|e| (e.0, e.1, e.2, e.3) == k)
    }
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
    let mut order: Vec<usize> = (0..crops.len()).collect();
    order.sort_by(|&a, &b| {
        let ra = crops[a].width as f64 / crops[a].height as f64;
        let rb = crops[b].width as f64 / crops[b].height as f64;
        ra.total_cmp(&rb)
    });

    for chunk in order.chunks(PaddleOcr::BATCH) {
        let widths: Vec<i32> = chunk
            .iter()
            .map(|&i| OcrMath::rec_width(crops[i].width, crops[i].height, height, 3200))
            .collect();
        let max_w = *widths.iter().max().unwrap_or(&8);
        let width = if fixed_shapes {
            // 0.4.6 M5b: 3 coarse widths, so the 3 live shapes never recompile on the NPU.
            OcrMath::rec_bucket_in(max_w, &OcrMath::REC_BUCKETS_ACCEL)
        } else {
            3200.min(((max_w + PaddleOcr::WIDTH_STEP - 1) / PaddleOcr::WIDTH_STEP) * PaddleOcr::WIDTH_STEP)
        };
        let n = if fixed_shapes {
            PaddleOcr::BATCH
        } else {
            chunk.len()
        };
        // E2: zeroize resized crops and recogniser input tensor on drop.
        let resized = crate::ZeroOnDrop::new(
            chunk
                .iter()
                .enumerate()
                .map(|(k, &i)| ImagePipeline::resize(&crops[i], widths[k].min(width), height, "bilinear"))
                .collect::<Vec<RgbImage>>(),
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
        for (k, &orig_idx) in chunk.iter().enumerate() {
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
    Ok(result)
}
