// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::engine::TextKind;
use crate::hosting::Log;
use crate::inference::{DeviceInfo, DeviceKind, HostTensor, IInferenceBackend, IInferenceSession};
use crate::models::embedding_table::EmbeddingTable;
use crate::models::image_pipeline::{ImagePipeline, RgbImage};
use crate::models::manifest::{
    FusionGraph, ModelManifest, TextGraph, VisionGraph,
};
use crate::models::tokenizer::GemmaTokenizer;
use crate::protocol::WorkerError;
use crate::vectors::VectorMath;

/// 0.4.3: the end of a `DeviceFailed` text for a graph this PC left out (`selection.json`).
/// Sweep 13 N5: when every device fails only for this reason, the model is "not installed" here,
/// not broken, and the worker says so (the agent then waits instead of failing captures).
pub const ABSENT_GRAPH: &str = "is not installed on this PC";

/// 0.4.6 M1: text-length layouts for the OpenVINO text tower. OpenVINO compiles one copy of the
/// text weights per static length; ONNX Runtime shares one dynamic session, so it keeps them all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextLayout {
    /// Every manifest length (64/256/320/512): the pre-0.4.6 behaviour, reference for the cosine gate.
    A,
    /// 512 only.
    B,
    /// 512 + 64.
    C,
    /// 512 + 320.
    D,
}

impl TextLayout {
    pub const fn lengths(self) -> &'static [i32] {
        match self {
            TextLayout::A => &[64, 256, 320, 512],
            TextLayout::B => &[512],
            TextLayout::C => &[512, 64],
            TextLayout::D => &[512, 320],
        }
    }
}

/// Layout used on every OpenVINO text device (CPU included, M-Q1). Switch to `C` or `D` if the
/// Optiplex latency run (`text_length_latency`) says so. A code constant, not a setting.
pub const OPENVINO_TEXT_LAYOUT: TextLayout = TextLayout::B;
/// Text lengths kept on OpenVINO: [`OPENVINO_TEXT_LAYOUT`]'s lengths.
pub const OPENVINO_TEXT_LENGTHS: &[i32] = OPENVINO_TEXT_LAYOUT.lengths();

static TEXT_LENGTHS_FOR_TEST: Mutex<Option<Vec<i32>>> = Mutex::new(None);

/// Test seam: overrides the kept OpenVINO text lengths for embedders built after this call
/// (`None` restores [`OPENVINO_TEXT_LENGTHS`]). Works in release builds too.
#[doc(hidden)]
pub fn set_text_lengths_for_test(lengths: Option<Vec<i32>>) {
    *TEXT_LENGTHS_FOR_TEST
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = lengths;
}

/// Parses a comma list of text lengths (`"512,64"`); `None` when empty or any item is not a
/// positive number.
pub fn parse_text_lengths(s: &str) -> Option<Vec<i32>> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.parse::<i32>() {
            Ok(n) if n > 0 => out.push(n),
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Override of the kept OpenVINO text lengths: the test seam first, then `BR_TEXT_LENGTHS`, which
/// only debug builds read (release builds ignore the variable).
fn text_lengths_override() -> Option<Vec<i32>> {
    if let Some(v) = TEXT_LENGTHS_FOR_TEST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Some(v);
    }
    if cfg!(debug_assertions)
        && let Ok(s) = std::env::var("BR_TEXT_LENGTHS")
    {
        return parse_text_lengths(&s);
    }
    None
}

/// Text lengths kept for compile on this backend. ORT: all (one dynamic session).
/// OpenVINO: `keep` filtered to lengths the manifest has; never empty (falls back to the longest).
pub fn kept_lengths(manifest_seqs: &[i32], openvino: bool, keep: &[i32]) -> Vec<i32> {
    if !openvino {
        return manifest_seqs.to_vec();
    }
    let kept: Vec<i32> = manifest_seqs
        .iter()
        .copied()
        .filter(|s| keep.contains(s))
        .collect();
    if !kept.is_empty() {
        return kept;
    }
    manifest_seqs.iter().copied().max().into_iter().collect()
}

/// Shortest text length in `text` that can carry the fusion pass for `n` soft tokens: same file,
/// `inputs_embeds`, `seq >= prefix + n + suffix`. Falls back to that exact length.
#[doc(hidden)]
pub fn fusion_seq_in(text: &[TextGraph], f: &FusionGraph, n: i32) -> i32 {
    let len = f.prefix_ids.len() as i32 + n + f.suffix_ids.len() as i32;
    text.iter()
        .filter(|t| {
            t.inputs_embeds.is_some() && t.file.eq_ignore_ascii_case(&f.file) && t.seq >= len
        })
        .map(|t| t.seq)
        .min()
        .unwrap_or(len)
}

/// Manifest-driven image/text embedder. Vision graphs run on `device`; text graphs (and the image's second pass)
/// on `text_device`, which equals `device` unless the benchmark chose a split (vision on NPU, text on CPU).
/// A manifest without vision graphs (BetterRecall Lite) gives a text-only embedder: `embed_image` refuses.
pub struct Embedder {
    backend: Arc<dyn IInferenceBackend>,
    cache_dir: Option<PathBuf>,
    tokenizer: GemmaTokenizer,
    table: Option<EmbeddingTable>,
    text: Vec<TextGraph>,
    vision: Option<VisionGraph>,
    sessions: HashMap<String, Box<dyn IInferenceSession>>,
    pub manifest: ModelManifest,
    pub device: DeviceInfo,
    pub text_device: DeviceInfo,
    /// Precision build loaded for multi-precision ONNX manifests (`"fp16"` | `"int8"`), or `None`
    /// for single-precision / OpenVINO IR manifests.
    pub precision: Option<String>,
    /// Text lengths dropped because `text_device` failed to compile them (NPU compiler limits).
    pub dropped_lengths: Vec<i32>,
}

impl Embedder {
    pub fn new(
        backend: Arc<dyn IInferenceBackend>,
        device: DeviceInfo,
        manifest: ModelManifest,
        image_tokens: i32,
        cache_dir: Option<PathBuf>,
        text_device: Option<DeviceInfo>,
    ) -> Result<Self, WorkerError> {
        Self::with_precision(
            backend,
            device,
            manifest,
            image_tokens,
            cache_dir,
            text_device,
            None,
        )
    }

    pub fn with_precision(
        backend: Arc<dyn IInferenceBackend>,
        device: DeviceInfo,
        manifest: ModelManifest,
        image_tokens: i32,
        cache_dir: Option<PathBuf>,
        text_device: Option<DeviceInfo>,
        precision: Option<String>,
    ) -> Result<Self, WorkerError> {
        let text_device = text_device.unwrap_or_else(|| device.clone());
        let tok_spec = manifest.tokenizer.clone().ok_or_else(|| {
            WorkerError::Internal(format!(
                "manifest {} lacks tokenizer or text graphs",
                manifest.name
            ))
        })?;
        if manifest.text.is_empty() {
            return Err(WorkerError::Internal(format!(
                "manifest {} lacks tokenizer or text graphs",
                manifest.name
            )));
        }
        let tokenizer = GemmaTokenizer::from_file(&manifest.path_of(&tok_spec.file), tok_spec)
            .map_err(WorkerError::Internal)?;
        let mut text = manifest.text.clone();
        text.sort_by_key(|t| t.seq);
        // 0.4.6 M1: on OpenVINO (any device, CPU included) keep only the chosen lengths of the
        // `inputs_embeds` text graphs; graphs fed by token ids (SigLIP 2 `text.xml`) stay as they are.
        if !backend.is_onnx_backend() {
            let seqs: Vec<i32> = text
                .iter()
                .filter(|t| t.inputs_embeds.is_some())
                .map(|t| t.seq)
                .collect();
            if !seqs.is_empty() {
                let keep = text_lengths_override().unwrap_or_else(|| OPENVINO_TEXT_LENGTHS.to_vec());
                let kept = kept_lengths(&seqs, true, &keep);
                text.retain(|t| t.inputs_embeds.is_none() || kept.contains(&t.seq));
            }
        }
        let vision = if manifest.vision.is_empty() {
            None
        } else {
            Some(Self::pick_vision(&manifest.vision, image_tokens).clone())
        };
        let need_table = text.iter().any(|t| t.inputs_embeds.is_some())
            || vision
                .as_ref()
                .and_then(|v| v.fusion.as_ref())
                .is_some_and(|f| f.inputs_embeds.is_some());
        let table = if need_table {
            let spec = manifest
                .embeddings
                .as_ref()
                .ok_or_else(|| WorkerError::Internal("manifest needs an embedding table".into()))?;
            let path = manifest.path_of(&spec.file);
            Some(EmbeddingTable::open(&path, spec).map_err(WorkerError::Internal)?)
        } else {
            None
        };
        Ok(Self {
            backend,
            cache_dir,
            tokenizer,
            table,
            text,
            vision,
            sessions: HashMap::new(),
            manifest,
            device,
            text_device,
            precision,
            dropped_lengths: Vec::new(),
        })
    }

    /// Configured image token budget; 0 for a text-only embedder.
    pub fn image_tokens(&self) -> i32 {
        self.vision.as_ref().map_or(0, |v| v.tokens)
    }

    /// Text lengths this embedder uses, ascending (after the OpenVINO filter and any dropped length).
    pub fn text_lengths(&self) -> Vec<i32> {
        self.text.iter().map(|t| t.seq).collect()
    }

    /// Text length the fusion pass of the configured budget runs at; `None` without a fused vision graph.
    pub fn fusion_text_seq(&self) -> Option<i32> {
        let v = self.vision.as_ref()?;
        let f = v.fusion.as_ref()?;
        f.inputs_embeds.as_ref()?;
        Some(self.fusion_seq(f, Self::max_soft_tokens(v)))
    }

    /// False for a text-only (Lite) embedder.
    pub fn has_vision(&self) -> bool {
        self.vision.is_some()
    }

    /// Token budgets this model offers (vision graphs), ascending; empty for a text-only embedder.
    pub fn budgets(&self) -> Vec<i32> {
        let mut b: Vec<i32> = self
            .manifest
            .vision
            .iter()
            .map(|v| v.tokens)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        b.sort_unstable();
        b
    }

    pub fn pick_vision(graphs: &[VisionGraph], tokens: i32) -> &VisionGraph {
        graphs
            .iter()
            .find(|v| v.tokens == tokens)
            .unwrap_or_else(|| {
                graphs
                    .iter()
                    .min_by_key(|v| (v.tokens - tokens).abs())
                    .expect("vision graphs non-empty")
            })
    }

    /// Keys of the sessions compiled so far.
    pub fn session_keys(&self) -> HashSet<String> {
        self.sessions.keys().cloned().collect()
    }

    /// Disposes every session not in `keep`: what a budget sweep compiled beyond the configured graphs (C13).
    pub fn drop_sessions_except(&mut self, keep: &HashSet<String>) {
        self.sessions.retain(|k, _| keep.contains(k));
    }

    /// 0.4.6 M6: unloads only compiled vision graph sessions, leaving text and fusion sessions
    /// loaded. `embed_image` recompiles cleanly on next use.
    pub fn drop_vision(&mut self) {
        let Some(ref v) = self.vision else {
            return;
        };
        let resolved = self
            .manifest
            .file_for_precision(
                &v.file,
                self.precision.as_deref(),
                self.backend.is_onnx_backend(),
            )
            .to_ascii_lowercase();
        let needle = format!("|{resolved}");
        self.sessions
            .retain(|k, _| !k.ends_with(&needle) && !k.contains(&format!("{needle}|")));
    }

    fn session(
        &mut self,
        file: &str,
        shapes: Option<&BTreeMap<String, Vec<i64>>>,
        device: &DeviceInfo,
    ) -> Result<&dyn IInferenceSession, WorkerError> {
        let file = self.manifest.file_for_precision(
            file,
            self.precision.as_deref(),
            self.backend.is_onnx_backend(),
        );
        let mut raw_key = format!("{}|{}", device.id, file);
        // ONNX Runtime ignores static shapes (dynamic graphs), so one session serves every text length
        // instead of one copy of the weights per length.
        let shapes_in_key = !self.backend.is_onnx_backend();
        if shapes_in_key && let Some(sh) = shapes {
            raw_key.push('|');
            for (idx, (k, dims)) in sh.iter().enumerate() {
                if idx > 0 {
                    raw_key.push(';');
                }
                raw_key.push_str(k);
                raw_key.push('=');
                for (di, d) in dims.iter().enumerate() {
                    if di > 0 {
                        raw_key.push('x');
                    }
                    raw_key.push_str(&d.to_string());
                }
            }
        }
        let key = raw_key.to_ascii_lowercase();
        if !self.sessions.contains_key(&key) && self.manifest.is_absent(&file) {
            // 0.4.3: this backend's graphs were left out on this PC; the device fails over and the
            // agent offers the download.
            crate::models::needs::need(&self.manifest, &[&file]);
            return Err(WorkerError::DeviceFailed(format!(
                "{} graph {file} {ABSENT_GRAPH}",
                self.manifest.name
            )));
        }
        if !self.sessions.contains_key(&key) {
            let map: Option<HashMap<String, Vec<i64>>> =
                shapes.map(|sh| sh.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
            let sess = self.backend.load(
                &self.manifest.path_of(&file),
                device,
                self.cache_dir.as_deref(),
                map.as_ref(),
            )?;
            self.sessions.insert(key.clone(), sess);
        }
        Ok(self.sessions.get(&key).expect("session inserted").as_ref())
    }

    fn embed_shapes(
        embeds_name: Option<&str>,
        mask_name: Option<&str>,
        seq: i32,
        dim: i32,
    ) -> Option<BTreeMap<String, Vec<i64>>> {
        let embeds = embeds_name?;
        let mut d = BTreeMap::new();
        d.insert(embeds.to_string(), vec![1, seq as i64, dim as i64]);
        if let Some(mask) = mask_name {
            d.insert(mask.to_string(), vec![1, seq as i64]);
        }
        Some(d)
    }

    fn text_shapes(&self, g: &TextGraph) -> Option<BTreeMap<String, Vec<i64>>> {
        let dim = self.table.as_ref().map(|t| t.dim).unwrap_or(0);
        Self::embed_shapes(g.inputs_embeds.as_deref(), g.attention_mask.as_deref(), g.seq, dim)
    }

    /// Static input shapes for a single dynamic `vision.onnx` reshaped to `v`'s `maxPatches`
    /// budget (used on OpenVINO devices such as NPU/iGPU so each budget compiles and caches
    /// separately). Returns `None` for legacy static IR `.xml` vision graphs or non-patch models.
    pub fn vision_shapes(v: &VisionGraph) -> Option<BTreeMap<String, Vec<i64>>> {
        let pos_name = v.positions_input.as_deref()?;
        if !v.file.to_ascii_lowercase().ends_with(".onnx") {
            return None;
        }
        let m = v.patch_budget() as i64;
        if m <= 0 || v.patch_size <= 0 {
            return None;
        }
        let patch_dim = (v.patch_size * v.patch_size * 3) as i64;
        let mut d = BTreeMap::new();
        d.insert(v.input.clone(), vec![1, m, patch_dim]);
        d.insert(pos_name.to_string(), vec![1, m, 2]);
        if let Some(ref pool_name) = v.pool_input
            && v.tokens > 0
        {
            d.insert(pool_name.clone(), vec![1, v.tokens as i64, m]);
        }
        Some(d)
    }

    fn max_soft_tokens(v: &VisionGraph) -> i32 {
        if v.positions_input.is_some() {
            v.tokens
        } else if v.soft_tokens > 0 {
            v.soft_tokens
        } else {
            v.tokens
        }
    }

    fn fusion_length(f: &FusionGraph, n: i32) -> i32 {
        f.prefix_ids.len() as i32 + n + f.suffix_ids.len() as i32
    }

    fn fusion_seq(&self, f: &FusionGraph, n: i32) -> i32 {
        fusion_seq_in(&self.text, f, n)
    }

    /// Compiles every graph this embedder will use. On an accelerator, a text length that fails to
    /// compile is dropped as long as one length stays.
    pub fn load_all(&mut self, text: bool, vision: bool) -> Result<(), WorkerError> {
        let dev = self.device.clone();
        let text_dev = self.text_device.clone();
        let vision_graph = if vision { self.vision.clone() } else { None };
        if let Some(ref v) = vision_graph {
            let shapes = Self::vision_shapes(v);
            self.session(&v.file, shapes.as_ref(), &dev)?;
        }
        if text {
            let snapshot = self.text.clone();
            for t in snapshot {
                let shapes = self.text_shapes(&t);
                let can_drop = text_dev.kind != DeviceKind::Cpu
                    && t.inputs_embeds.is_some()
                    && self.text.len() > 1
                    && self.text.last().is_some_and(|last| last.seq != t.seq);
                if let Err(e) = self.session(&t.file, shapes.as_ref(), &text_dev).map(|_| ()) {
                    match e {
                        WorkerError::DeviceFailed(_) if can_drop => {
                            self.text.retain(|x| x.seq != t.seq);
                            self.dropped_lengths.push(t.seq);
                            Log::info(&format!(
                                "{}: text length {} does not compile on {}; using longer lengths",
                                self.manifest.name, t.seq, text_dev.id
                            ));
                        }
                        other => return Err(other),
                    }
                }
            }
            let lengths: Vec<String> = self.text.iter().map(|t| t.seq.to_string()).collect();
            Log::info(&format!(
                "{}: text lengths [{}] on {}",
                self.manifest.name,
                lengths.join(","),
                text_dev.id
            ));
        }
        if let Some(ref v) = vision_graph
            && let Some(ref f) = v.fusion
        {
            let seq = self.fusion_seq(f, Self::max_soft_tokens(v));
            let dim = self.table.as_ref().map(|t| t.dim).unwrap_or(0);
            let shapes = Self::embed_shapes(
                f.inputs_embeds.as_deref(),
                f.attention_mask_input.as_deref(),
                seq,
                dim,
            );
            self.session(&f.file, shapes.as_ref(), &text_dev)?;
        }
        Ok(())
    }

    pub fn embed_text(&mut self, text: &str, kind: TextKind) -> Result<Vec<f32>, WorkerError> {
        let prompts = self.manifest.prompts.clone().unwrap_or_default();
        let template = if kind == TextKind::Query {
            &prompts.query
        } else {
            &prompts.document
        };
        let prompt = template.replace("{text}", text);
        let max_seq = self.text.last().map(|t| t.seq as usize).unwrap_or(0);
        let ids = self.tokenizer.encode(&prompt, max_seq);
        let pad_to_max = self
            .manifest
            .tokenizer
            .as_ref()
            .is_some_and(|t| t.pad_to_max);
        let graph = if pad_to_max {
            self.text.last().expect("text graphs non-empty").clone()
        } else {
            self.text
                .iter()
                .find(|t| t.seq as usize >= ids.len())
                .cloned()
                .ok_or_else(|| WorkerError::Internal("encoded text exceeds longest graph".into()))?
        };
        let seq = graph.seq as usize;
        let mut padded = vec![self.tokenizer.pad_id(); seq];
        let mut mask = vec![0i64; seq];
        for (i, &id) in ids.iter().enumerate() {
            padded[i] = id;
            mask[i] = 1;
        }

        let mut feed = Vec::new();
        if let Some(ref embeds_name) = graph.inputs_embeds {
            let table = self
                .table
                .as_ref()
                .ok_or_else(|| WorkerError::Internal("missing embedding table".into()))?;
            let dim = table.dim as usize;
            let mut emb = vec![0.0f32; seq * dim];
            table.gather(&padded, &mut emb).map_err(WorkerError::Internal)?;
            feed.push(HostTensor::f(
                embeds_name.clone(),
                emb,
                &[1, graph.seq as i64, dim as i64],
            ));
        } else {
            feed.push(HostTensor::l(
                graph.input_ids.clone(),
                padded,
                &[1, graph.seq as i64],
            ));
        }
        if let Some(ref mask_name) = graph.attention_mask {
            feed.push(HostTensor::l(
                mask_name.clone(),
                mask,
                &[1, graph.seq as i64],
            ));
        }
        let shapes = self.text_shapes(&graph);
        let text_dev = self.text_device.clone();
        let outs = self.session(&graph.file, shapes.as_ref(), &text_dev)?.run(&feed)?;
        self.take(&outs, &graph.output)
    }

    /// Embeds an image at the configured token budget, or at `tokens` (bench) when given.
    /// A text-only embedder answers `Bad request.`: the agent sets that capture aside and goes on.
    pub fn embed_image(
        &mut self,
        image: &RgbImage,
        tokens: Option<i32>,
    ) -> Result<Vec<f32>, WorkerError> {
        let Some(configured) = self.vision.as_ref() else {
            return Err(Self::no_image_model());
        };
        let v = match tokens {
            Some(t) => Self::pick_vision(&self.manifest.vision, t).clone(),
            None => configured.clone(),
        };
        let dev = self.device.clone();
        let (vout, n) = if let Some(ref pos_name) = v.positions_input {
            let p = ImagePipeline::to_patches(image, &v)?;
            let m = v.patch_budget() as i64;
            let patch_dim = (p.patches.len() as i64) / m;
            let mut inputs = vec![
                HostTensor::f(v.input.clone(), p.patches, &[1, m, patch_dim]),
                HostTensor::l(pos_name.clone(), p.positions, &[1, m, 2]),
            ];
            if let Some(ref pool_name) = v.pool_input
                && let Some(pool) = p.pool_weights
            {
                inputs.push(HostTensor::f(
                    pool_name.clone(),
                    pool,
                    &[1, v.tokens as i64, m],
                ));
            }
            let shapes = Self::vision_shapes(&v);
            let out = self.session(&v.file, shapes.as_ref(), &dev)?.run(&inputs)?;
            (out, p.soft_tokens)
        } else {
            let pixels = ImagePipeline::to_tensor(image, v.height, v.width, &v.preprocess);
            let inputs = [HostTensor::f(
                v.input.clone(),
                pixels,
                &[1, 3, v.height as i64, v.width as i64],
            )];
            let out = self.session(&v.file, None, &dev)?.run(&inputs)?;
            (out, Self::max_soft_tokens(&v))
        };

        let Some(ref f) = v.fusion else {
            return self.take(&vout, &v.output);
        };
        let soft = vout
            .get(&v.output)
            .and_then(|t| t.floats.as_ref())
            .ok_or_else(|| WorkerError::DeviceFailed(format!("vision output {} missing", v.output)))?;

        let text_dev = self.text_device.clone();
        if let Some(ref embeds_name) = f.inputs_embeds {
            let table = self
                .table
                .as_ref()
                .ok_or_else(|| WorkerError::Internal("missing embedding table".into()))?;
            let dim = table.dim as usize;
            let slots = (soft.len() / dim) as i32;
            let max_soft = Self::max_soft_tokens(&v);
            if slots != max_soft {
                return Err(WorkerError::DeviceFailed(format!(
                    "vision tower gave {slots} soft tokens, manifest says {max_soft}"
                )));
            }
            if n > slots {
                return Err(WorkerError::DeviceFailed(format!(
                    "image needs {n} soft tokens, graph has {slots}"
                )));
            }
            let nu = n as usize;
            if VectorMath::has_non_finite(&soft[..nu * dim]) {
                return Err(WorkerError::DeviceFailed(format!(
                    "{} vision tower output contains NaN",
                    self.device.label()
                )));
            }
            let len = Self::fusion_length(f, n) as usize;
            let seq = self.fusion_seq(f, n);
            let sequ = seq as usize;
            let ids = vec![self.tokenizer.pad_id(); sequ];
            let mut emb = crate::ZeroOnDrop::new(vec![0.0f32; sequ * dim]);
            table
                .gather(&f.prefix_ids, &mut emb)
                .map_err(WorkerError::Internal)?;
            let prefix_off = f.prefix_ids.len() * dim;
            emb[prefix_off..prefix_off + nu * dim].copy_from_slice(&soft[..nu * dim]);
            table
                .gather(&f.suffix_ids, &mut emb[(f.prefix_ids.len() + nu) * dim..])
                .map_err(WorkerError::Internal)?;
            if sequ > len {
                table
                    .gather(&ids[len..], &mut emb[len * dim..])
                    .map_err(WorkerError::Internal)?;
            }
            // Keep `ids` mute warning away (`ids` acts as constant pad-id slice when sequ > len).
            let _ = ids.len();
            let mut mask = vec![0i64; sequ];
            mask[..len].fill(1);
            let mut feed = vec![HostTensor::f(
                embeds_name.clone(),
                std::mem::take(&mut *emb),
                &[1, seq as i64, dim as i64],
            )];
            if let Some(ref mask_name) = f.attention_mask_input {
                feed.push(HostTensor::l(mask_name.clone(), mask, &[1, seq as i64]));
            }
            let shapes = Self::embed_shapes(
                f.inputs_embeds.as_deref(),
                f.attention_mask_input.as_deref(),
                seq,
                table.dim,
            );
            let out = self
                .session(&f.file, shapes.as_ref(), &text_dev)?
                .run(&feed)?;
            self.take(&out, &f.output)
        } else {
            if VectorMath::has_non_finite(soft) {
                return Err(WorkerError::DeviceFailed(format!(
                    "{} vision tower output contains NaN",
                    self.device.label()
                )));
            }
            let mut feed = vec![HostTensor::f(
                f.image_embeds_input.clone(),
                soft.clone(),
                &vout[&v.output].shape,
            )];
            if let Some(ref ids_name) = f.input_ids_input {
                feed.push(HostTensor::l(
                    ids_name.clone(),
                    f.input_ids.clone(),
                    &[1, f.input_ids.len() as i64],
                ));
            }
            if let Some(ref mask_name) = f.attention_mask_input {
                let mask = vec![1i64; f.input_ids.len()];
                let mask_len = mask.len() as i64;
                feed.push(HostTensor::l(mask_name.clone(), mask, &[1, mask_len]));
            }
            let out = self.session(&f.file, None, &text_dev)?.run(&feed)?;
            self.take(&out, &f.output)
        }
    }

    /// Error of `embed_image` on a text-only embedder. Sweep 10 M1: "model not installed", so
    /// the agent keeps the screen queued until the Full embedder is in (a Lite -> Full switch
    /// saves the edition before its download finishes) instead of failing it for good.
    pub fn no_image_model() -> WorkerError {
        WorkerError::ModelNotInstalled("image embedder".to_string())
    }

    fn take(
        &self,
        outputs: &HashMap<String, HostTensor>,
        name: &str,
    ) -> Result<Vec<f32>, WorkerError> {
        let t = outputs
            .get(name)
            .and_then(|x| x.floats.as_ref())
            .ok_or_else(|| WorkerError::DeviceFailed(format!("output {name} missing")))?;
        let dim = if self.manifest.dim > 0 {
            self.manifest.dim as usize
        } else {
            t.len()
        };
        if t.len() < dim {
            return Err(WorkerError::DeviceFailed(format!(
                "output {name} shorter than {dim}"
            )));
        }
        let mut v = t[..dim].to_vec();
        VectorMath::l2_normalize_in_place(&mut v);
        Ok(v)
    }
}
