// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hosting::settings::strip_jsonc;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelManifest {
    pub name: String,
    pub id: String,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub precisions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_version: Option<i32>,
    pub licence: String,
    pub source: String,
    pub dim: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokenizer: Option<TokenizerSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embeddings: Option<EmbeddingTableSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<PromptSpec>,
    pub text: Vec<TextGraph>,
    pub vision: Vec<VisionGraph>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<NsfwFilterSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nsfw_head: Option<NsfwHeadSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr: Option<OcrSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ner: Option<NerSpec>,
    pub files: Vec<ManifestFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onnx: Option<HashMap<String, String>>,
    #[serde(skip)]
    pub hash: String,
    #[serde(skip)]
    pub dir: PathBuf,
    #[serde(skip)]
    pub absent: Vec<String>,
}

impl ModelManifest {
    pub fn is_text_only(&self) -> bool {
        self.vision.is_empty()
    }

    pub fn text_only(mut self) -> Self {
        self.vision.clear();
        self
    }

    pub fn path_of(&self, file: &str) -> PathBuf {
        self.dir.join(file)
    }

    pub fn file_for<'a>(&'a self, file: &'a str, onnx_runtime: bool) -> &'a str {
        if onnx_runtime
            && let Some(ref map) = self.onnx
            && let Some(twin) = map.get(file)
        {
            return twin.as_str();
        }
        file
    }

    pub fn precisions(&self) -> &[String] {
        &self.precisions
    }

    pub fn has_precisions(&self) -> bool {
        !self.precisions.is_empty()
    }

    pub fn text_identity(&self) -> &str {
        self.text_revision
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.revision)
    }

    pub fn file_for_precision(
        &self,
        file: &str,
        precision: Option<&str>,
        onnx_runtime: bool,
    ) -> String {
        if self.has_precisions() {
            let p = match precision.filter(|p| !p.is_empty()) {
                Some(p) => p.to_string(),
                None => self
                    .available_precisions()
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| self.precisions.first().cloned().unwrap_or_default()),
            };
            if !p.is_empty() {
                return br_contracts::embedding_models::precision_file(file, &p);
            }
        }
        self.file_for(file, onnx_runtime).to_string()
    }

    pub fn precision_present(&self, precision: &str) -> bool {
        if !self.precisions.iter().any(|p| p == precision) {
            return false;
        }
        let mut logicals: Vec<&str> = Vec::new();
        for t in &self.text {
            if !t.file.is_empty() && !logicals.contains(&t.file.as_str()) {
                logicals.push(&t.file);
            }
        }
        for v in &self.vision {
            if !v.file.is_empty() && !logicals.contains(&v.file.as_str()) {
                logicals.push(&v.file);
            }
            if let Some(ref f) = v.fusion
                && !f.file.is_empty()
                && !logicals.contains(&f.file.as_str())
            {
                logicals.push(&f.file);
            }
        }
        !logicals.is_empty()
            && logicals.into_iter().all(|logical| {
                let real = br_contracts::embedding_models::precision_file(logical, precision);
                self.has_file(&real)
            })
    }

    pub fn available_precisions(&self) -> Vec<String> {
        self.precisions
            .iter()
            .filter(|p| self.precision_present(p))
            .cloned()
            .collect()
    }

    pub fn installed_precision(&self, usual: &str, mut allowed: impl FnMut(&str) -> bool) -> String {
        if !self.has_precisions() || self.precision_present(usual) {
            return usual.to_string();
        }
        self.available_precisions().into_iter().find(|p| allowed(p)).unwrap_or_else(|| usual.to_string())
    }

    pub fn try_load(dir: &Path) -> Result<Option<Self>, io::Error> {
        let path = dir.join("manifest.json");
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        let text = String::from_utf8(bytes.clone())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let clean = strip_jsonc(&text);
        let mut m: Self = serde_json::from_str(&clean)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let digest = Sha256::digest(&bytes);
        m.hash = digest.iter().map(|b| format!("{b:02x}")).collect();
        m.dir = dir.to_path_buf();
        Ok(Some(m))
    }

    pub fn files_present(&self) -> Result<(), String> {
        match self.absent_files()? {
            v if v.is_empty() => Ok(()),
            v => Err(v[0].clone()),
        }
    }

    pub fn absent_files(&self) -> Result<Vec<String>, String> {
        let mut absent = Vec::new();
        for f in &self.files {
            let p = self.path_of(&f.file);
            match fs::metadata(&p) {
                Ok(meta) if meta.is_file() => {
                    if f.size > 0 && meta.len() != f.size as u64 {
                        return Err(f.file.clone());
                    }
                }
                Ok(_) => return Err(f.file.clone()),
                Err(_) => absent.push(f.file.clone()),
            }
        }
        Ok(absent)
    }

    pub fn is_absent(&self, file: &str) -> bool {
        self.absent.iter().any(|f| f == file)
    }

    pub fn has_file(&self, file: &str) -> bool {
        self.files.iter().any(|f| f.file == file) && !self.is_absent(file)
    }

    pub fn rec_variant_present(&self, r: &OcrRecSpec) -> bool {
        match br_contracts::ocr_models::OcrModel::from_manifest(&r.model) {
            Some(m) => {
                m.precisions().iter().any(|&p| self.has_file(m.file(p)))
                    && !r.dict.is_empty()
                    && !self.is_absent(&r.dict)
            }
            None => false,
        }
    }

    pub fn ocr_model_id(&self, model: &str) -> Option<String> {
        let spec = self.ocr.as_ref()?;
        if spec.det.file.is_empty() || self.is_absent(&spec.det.file) {
            return None;
        }
        let primary = spec
            .rec
            .iter()
            .find(|r| !r.model.is_empty() && r.model == model && self.rec_variant_present(r))?;
        let sha = self
            .files
            .iter()
            .find(|f| f.file == primary.file)
            .map(|f| f.sha256.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(self.hash.as_str());
        let short: String = sha.chars().take(12).collect();
        Some(format!("{}@{}", primary.file, short))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ManifestFile {
    pub file: String,
    pub size: i64,
    pub sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TokenizerSpec {
    pub file: String,
    pub add_bos: bool,
    pub add_eos: bool,
    pub bos_id: i64,
    pub eos_id: i64,
    pub pad_id: i64,
    pub lowercase: bool,
    pub pad_to_max: bool,
}

impl Default for TokenizerSpec {
    fn default() -> Self {
        Self {
            file: "tokenizer.model".to_string(),
            add_bos: true,
            add_eos: true,
            bos_id: 2,
            eos_id: 1,
            pad_id: 0,
            lowercase: false,
            pad_to_max: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct PromptSpec {
    pub query: String,
    pub document: String,
}

impl Default for PromptSpec {
    fn default() -> Self {
        Self {
            query: "{text}".to_string(),
            document: "{text}".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TextGraph {
    pub file: String,
    pub seq: i32,
    pub input_ids: String,
    #[serde(
        default = "default_attention_mask",
        skip_serializing_if = "Option::is_none"
    )]
    pub attention_mask: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs_embeds: Option<String>,
    pub output: String,
}

impl Default for TextGraph {
    fn default() -> Self {
        Self {
            file: String::new(),
            seq: 0,
            input_ids: "input_ids".to_string(),
            attention_mask: default_attention_mask(),
            inputs_embeds: None,
            output: "embedding".to_string(),
        }
    }
}

fn default_attention_mask() -> Option<String> {
    Some("attention_mask".to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct EmbeddingTableSpec {
    pub file: String,
    pub rows: i32,
    pub dim: i32,
    #[serde(rename = "dType", default = "default_bf16")]
    pub dtype: String,
    pub scale: f32,
}

impl Default for EmbeddingTableSpec {
    fn default() -> Self {
        Self {
            file: "embed_tokens.bf16".to_string(),
            rows: 0,
            dim: 0,
            dtype: default_bf16(),
            scale: 1.0,
        }
    }
}

fn default_bf16() -> String {
    "bf16".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct VisionGraph {
    pub tokens: i32,
    pub soft_tokens: i32,
    pub file: String,
    pub input: String,
    pub output: String,
    pub height: i32,
    pub width: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub positions_input: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_input: Option<String>,
    pub patch_size: i32,
    pub pool: i32,
    pub max_patches: i32,
    pub preprocess: ImagePreprocessSpec,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fusion: Option<FusionGraph>,
}

impl Default for VisionGraph {
    fn default() -> Self {
        Self {
            tokens: 0,
            soft_tokens: 0,
            file: String::new(),
            input: "pixel_values".to_string(),
            output: "image_embeds".to_string(),
            height: 0,
            width: 0,
            positions_input: None,
            pool_input: None,
            patch_size: 16,
            pool: 3,
            max_patches: 0,
            preprocess: ImagePreprocessSpec::default(),
            fusion: None,
        }
    }
}

impl VisionGraph {
    pub fn patch_budget(&self) -> i32 {
        if self.max_patches > 0 {
            self.max_patches
        } else {
            self.tokens * self.pool * self.pool
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct FusionGraph {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs_embeds: Option<String>,
    pub prefix_ids: Vec<i64>,
    pub suffix_ids: Vec<i64>,
    pub image_embeds_input: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_ids_input: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention_mask_input: Option<String>,
    pub input_ids: Vec<i64>,
    pub output: String,
}

impl Default for FusionGraph {
    fn default() -> Self {
        Self {
            file: String::new(),
            inputs_embeds: None,
            prefix_ids: Vec::new(),
            suffix_ids: Vec::new(),
            image_embeds_input: "image_embeds".to_string(),
            input_ids_input: None,
            attention_mask_input: None,
            input_ids: Vec::new(),
            output: "embedding".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ImagePreprocessSpec {
    pub resample: String,
    pub rescale: f32,
    pub mean: Vec<f32>,
    pub std: Vec<f32>,
    pub fit: String,
    pub pad_value: f32,
}

impl Default for ImagePreprocessSpec {
    fn default() -> Self {
        Self {
            resample: "bicubic".to_string(),
            rescale: 1.0 / 255.0,
            mean: vec![0.5, 0.5, 0.5],
            std: vec![0.5, 0.5, 0.5],
            fit: "stretch".to_string(),
            pad_value: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct FilterThresholds {
    pub nsfw: f64,
    pub border: f64,
}

impl Default for FilterThresholds {
    fn default() -> Self {
        Self {
            nsfw: 0.7,
            border: 0.8,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct NsfwFilterSpec {
    pub file: String,
    pub input: String,
    pub cells_output: String,
    pub frame_output: String,
    pub fit: [i32; 2],
    pub pad: [i32; 2],
    pub stride: i32,
    pub resample: String,
    pub rescale: f32,
    pub classes: Vec<String>,
    pub block_borderline: bool,
    pub thresholds: BTreeMap<String, FilterThresholds>,
}

impl Default for NsfwFilterSpec {
    fn default() -> Self {
        Self {
            file: "model.onnx".to_string(),
            input: "image".to_string(),
            cells_output: "cells".to_string(),
            frame_output: "frame".to_string(),
            fit: [1280, 720],
            pad: [1280, 736],
            stride: 32,
            resample: "bilinear".to_string(),
            rescale: 1.0 / 255.0,
            classes: vec![
                "safe".to_string(),
                "borderline".to_string(),
                "nsfw".to_string(),
            ],
            block_borderline: true,
            thresholds: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Platt {
    pub t: f64,
    pub a: f64,
}

impl Default for Platt {
    fn default() -> Self {
        Self { t: 0.0, a: 1.0 }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct HeadCalibration {
    pub yes: Platt,
    pub border: Platt,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct HeadBuild {
    pub file: String,
    pub calibration: BTreeMap<String, HeadCalibration>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct NsfwHeadSpec {
    pub version: String,
    pub input: String,
    pub output: String,
    pub tokens: Vec<i32>,
    pub block_borderline: bool,
    pub builds: BTreeMap<String, HeadBuild>,
}

impl Default for NsfwHeadSpec {
    fn default() -> Self {
        Self {
            version: String::new(),
            input: "vector".to_string(),
            output: "scores".to_string(),
            tokens: Vec::new(),
            block_borderline: true,
            builds: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct OcrSpec {
    pub det: OcrDetSpec,
    pub rec: Vec<OcrRecSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct OcrDetSpec {
    pub file: String,
    pub input: String,
    pub thresh: f32,
    pub box_thresh: f32,
    pub unclip: f32,
    pub mean: Vec<f32>,
    pub std: Vec<f32>,
    pub max_side: i32,
}

impl Default for OcrDetSpec {
    fn default() -> Self {
        Self {
            file: "det.onnx".to_string(),
            input: "x".to_string(),
            thresh: 0.2,
            box_thresh: 0.45,
            unclip: 1.4,
            mean: vec![0.485, 0.456, 0.406],
            std: vec![0.229, 0.224, 0.225],
            max_side: 1920,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct OcrRecSpec {
    pub name: String,
    pub file: String,
    pub dict: String,
    pub input: String,
    pub height: i32,
    pub languages: Vec<String>,
    pub classes: i32,
    pub replaces_main: bool,
    pub model: String,
}

impl Default for OcrRecSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            file: String::new(),
            dict: String::new(),
            input: "x".to_string(),
            height: 48,
            languages: Vec::new(),
            classes: 0,
            replaces_main: false,
            model: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct NerSpec {
    pub file: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cpu_file: String,
    pub tokenizer: String,
    pub input_ids: String,
    pub attention_mask: String,
    pub output: String,
    pub max_tokens: i32,
    pub labels: Vec<String>,
    pub entities: HashMap<String, String>,
}

impl Default for NerSpec {
    fn default() -> Self {
        Self {
            file: "model.onnx".to_string(),
            cpu_file: String::new(),
            tokenizer: "tokenizer.json".to_string(),
            input_ids: "input_ids".to_string(),
            attention_mask: "attention_mask".to_string(),
            output: "logits".to_string(),
            max_tokens: 512,
            labels: Vec::new(),
            entities: HashMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "br-manifest-test-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn new_onnx_precision_manifest_parses_and_resolves_files() {
        let _why = br_testwhy::why!("documented: BetterRecall Embedding 1.0 manifest format resolves fp16/int8 ONNX files and textRevision identity (agents.md 3.3)");
        let json = r#"{
            "name": "embeddinggemma-2",
            "id": "Celarvel/BetterRecall-Embedding-1.0",
            "revision": "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3",
            "textRevision": "f9972ac22e696a105c482202646979e33e4b5a1e",
            "precisions": ["fp16", "int8"],
            "dim": 768,
            "text": [{"file": "text.onnx", "seq": 64, "inputsEmbeds": "inputs_embeds", "attentionMask": "attention_mask", "output": "embedding"}],
            "vision": [{"tokens": 140, "file": "vision.onnx", "positionsInput": "position_ids", "poolInput": "pool_weights", "patchSize": 16, "pool": 3, "maxPatches": 1260, "fusion": {"file": "text.onnx", "inputsEmbeds": "inputs_embeds", "attentionMaskInput": "attention_mask", "prefixIds": [2, 255999], "suffixIds": [258882, 1], "output": "embedding"}}],
            "files": [
                {"file": "text.fp16.onnx", "size": 4, "sha256": "a"},
                {"file": "text.int8.onnx", "size": 4, "sha256": "b"},
                {"file": "vision.fp16.onnx", "size": 4, "sha256": "c"},
                {"file": "vision.int8.onnx", "size": 4, "sha256": "d"}
            ]
        }"#;
        let dir = temp_dir("new-onnx");
        fs::write(dir.join("manifest.json"), json).unwrap();
        fs::write(dir.join("text.int8.onnx"), b"1234").unwrap();
        fs::write(dir.join("vision.int8.onnx"), b"1234").unwrap();

        let mut m = ModelManifest::try_load(&dir).unwrap().unwrap();
        m.absent = m.absent_files().unwrap();

        assert!(m.has_precisions());
        assert_eq!(m.precisions(), &["fp16", "int8"]);
        assert_eq!(m.text_identity(), "f9972ac22e696a105c482202646979e33e4b5a1e");
        assert_eq!(m.file_for_precision("text.onnx", Some("fp16"), false), "text.fp16.onnx");
        assert_eq!(m.file_for_precision("vision.onnx", Some("int8"), true), "vision.int8.onnx");
        assert!(m.precision_present("int8"));
        assert!(!m.precision_present("fp16"));
        let _back = br_testwhy::why!("hand-check round 1 of 0.8.0, check 173: search could not go back from the graphics to the processor, because the processor asked for a build that was not installed; now an installed build is taken");
        assert_eq!(m.installed_precision("fp16", |_| true), "int8");
        assert_eq!(m.installed_precision("fp16", |p| p != "int8"), "fp16");
        assert_eq!(m.installed_precision("int8", |_| true), "int8");
        assert_eq!(m.available_precisions(), vec!["int8".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_ir_manifest_still_parses_and_loads() {
        let _why = br_testwhy::why!("documented: legacy OpenVINO IR + ONNX map manifest format remains loadable without precisions field (agents.md 3.3)");
        let json = r#"{
            "name": "embeddinggemma-2",
            "id": "google/embeddinggemma-2",
            "revision": "f9972ac22e696a105c482202646979e33e4b5a1e",
            "dim": 768,
            "text": [{"file": "text.xml", "seq": 64}],
            "vision": [{"tokens": 140, "file": "vision_140.xml", "maxPatches": 1260}],
            "onnx": {"text.xml": "text.onnx", "vision_140.xml": "vision.onnx"},
            "files": [
                {"file": "text.xml", "size": 3, "sha256": "a"},
                {"file": "text.bin", "size": 3, "sha256": "b"}
            ]
        }"#;
        let dir = temp_dir("old-ir");
        fs::write(dir.join("manifest.json"), json).unwrap();
        fs::write(dir.join("text.xml"), b"xml").unwrap();
        fs::write(dir.join("text.bin"), b"bin").unwrap();

        let m = ModelManifest::try_load(&dir).unwrap().unwrap();
        assert!(!m.has_precisions());
        assert_eq!(m.text_identity(), "f9972ac22e696a105c482202646979e33e4b5a1e");
        assert_eq!(m.file_for_precision("text.xml", None, false), "text.xml");
        assert_eq!(m.file_for_precision("text.xml", None, true), "text.onnx");
        assert!(m.files_present().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nsfw_filter_and_embedding_head_manifests_parse() {
        let _why = br_testwhy::why!("documented: nsfw-filter CNN and Embedding 1.1 nsfwHead manifest schemas parse fit/pad, thresholds, and calibration (agents.md 3.3)");
        let filter_json = r#"{
            "name": "nsfw-filter",
            "id": "Celarvel/Celarvel-NSFW-Filter-1.0",
            "revision": "rev1",
            "licence": "Apache-2.0",
            "precisions": ["fp32", "fp16", "int8"],
            "filter": {
                "file": "model.onnx",
                "input": "image",
                "cellsOutput": "cells",
                "frameOutput": "frame",
                "fit": [1280, 720],
                "pad": [1280, 736],
                "stride": 32,
                "resample": "bilinear",
                "rescale": 0.003921569,
                "classes": ["safe", "borderline", "nsfw"],
                "blockBorderline": true,
                "thresholds": {
                    "fp32": {"nsfw": 0.7, "border": 0.8},
                    "fp16": {"nsfw": 0.7, "border": 0.8},
                    "int8": {"nsfw": 0.45, "border": 0.65}
                }
            }
        }"#;
        let fm: ModelManifest = serde_json::from_str(filter_json).expect("parse nsfw-filter");
        let f = fm.filter.as_ref().expect("filter");
        assert_eq!([1280, 720], f.fit);
        assert_eq!([1280, 736], f.pad);
        assert!((f.thresholds["int8"].nsfw - 0.45).abs() < 1e-9);
        assert!((f.thresholds["int8"].border - 0.65).abs() < 1e-9);

        let emb_json = r#"{
            "name": "embeddinggemma-2",
            "id": "Celarvel/BetterRecall-Embedding-1.0",
            "revision": "1b1bd175ea6bde4a4140be6404cb4b4af9122aa3",
            "textRevision": "f9972ac22e696a105c482202646979e33e4b5a1e",
            "release": "1.1",
            "dim": 768,
            "nsfwHead": {
                "version": "1.1",
                "input": "vector",
                "output": "scores",
                "tokens": [70, 140, 280],
                "blockBorderline": true,
                "builds": {
                    "fp16": {
                        "file": "nsfw_head.fp32.onnx",
                        "calibration": {
                            "70": {"yes": {"t": 0.1, "a": 2.0}, "border": {"t": -0.2, "a": 1.5}}
                        }
                    },
                    "int8": {
                        "file": "nsfw_head.int8.onnx",
                        "calibration": {
                            "70": {"yes": {"t": 0.15, "a": 1.8}, "border": {"t": -0.1, "a": 1.4}}
                        }
                    }
                }
            }
        }"#;
        let em: ModelManifest = serde_json::from_str(emb_json).expect("parse emb 1.1");
        assert_eq!(Some("1.1"), em.release.as_deref());
        let h = em.nsfw_head.as_ref().expect("nsfw_head");
        assert_eq!("nsfw_head.fp32.onnx", h.builds["fp16"].file);
        assert_eq!("nsfw_head.int8.onnx", h.builds["int8"].file);
        assert!((h.builds["fp16"].calibration["70"].yes.t - 0.1).abs() < 1e-9);
    }
}
