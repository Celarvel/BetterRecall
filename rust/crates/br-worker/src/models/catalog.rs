// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::path::{Path, PathBuf};

use crate::hosting::Log;
use crate::models::manifest::ModelManifest;

pub struct ModelCatalog;

impl ModelCatalog {
    pub const EMBEDDING_GEMMA: &'static str = "embeddinggemma-2";
    pub const EMBEDDING_GEMMA_LITE: &'static str = "embeddinggemma-2-lite";
    pub const SIGLIP: &'static str = "siglip2-base";
    pub const WHISPER: &'static str = "whisper-large-v3-turbo";
    pub const WHISPER_SMALL: &'static str = "whisper-small";
    pub const WHISPER_BASE: &'static str = "whisper-base";
    pub const VAD: &'static str = "silero-vad";
    pub const NSFW_FILTER: &'static str = br_contracts::nsfw::FILTER_COMPONENT;
    pub const OCR: &'static str = "ocr";
    pub const NER: &'static str = "ner";
    pub const WINDOWS_OCR: &'static str = "windows-ocr";

    pub const VAD_FILE: &'static str = "silero_vad.onnx";

    pub fn dir(model_dir: &Path, name: &str) -> PathBuf {
        model_dir.join(name)
    }

    pub fn load(model_dir: &Path, name: &str) -> Option<ModelManifest> {
        let mut m = match ModelManifest::try_load(&Self::dir(model_dir, name)) {
            Ok(Some(m)) => m,
            Ok(None) => return None,
            Err(e) => {
                Log::warn(&format!("model {name}: manifest unreadable ({e})"));
                return None;
            }
        };
        match m.absent_files() {
            Ok(absent) => m.absent = absent,
            Err(bad) => {
                Log::warn(&format!("model {name}: file {bad} has the wrong size"));
                return None;
            }
        }
        Some(m)
    }

    pub fn load_embedder(model_dir: &Path) -> Option<ModelManifest> {
        Self::load(model_dir, Self::EMBEDDING_GEMMA)
            .or_else(|| Self::load(model_dir, Self::EMBEDDING_GEMMA_LITE))
    }

    pub fn lite_installed(model_dir: &Path) -> bool {
        Self::load(model_dir, Self::EMBEDDING_GEMMA).is_none()
            && Self::load(model_dir, Self::EMBEDDING_GEMMA_LITE).is_some()
    }

    pub fn load_embedder_for(model_dir: &Path, lite_edition: bool) -> Option<ModelManifest> {
        if !lite_edition {
            return Self::load_embedder(model_dir);
        }
        Self::load(model_dir, Self::EMBEDDING_GEMMA_LITE)
            .or_else(|| Self::load(model_dir, Self::EMBEDDING_GEMMA).map(ModelManifest::text_only))
    }

    pub fn text_only_for(model_dir: &Path, lite_edition: bool) -> bool {
        if lite_edition {
            Self::load_embedder_for(model_dir, true).is_some()
        } else {
            Self::lite_installed(model_dir)
        }
    }

    pub fn whisper_present_named(model_dir: &Path, name: &str) -> bool {
        let d = Self::dir(model_dir, name);
        d.join("openvino_encoder_model.xml").is_file()
            && d.join("openvino_decoder_model.xml").is_file()
            && d.join("openvino_tokenizer.xml").is_file()
            && d.join("openvino_detokenizer.xml").is_file()
    }

    pub fn whisper_present(model_dir: &Path) -> bool {
        [Self::WHISPER, Self::WHISPER_SMALL, Self::WHISPER_BASE]
            .into_iter()
            .any(|name| Self::whisper_present_named(model_dir, name))
    }

    pub fn vad_path(model_dir: &Path) -> Option<PathBuf> {
        let p = Self::dir(model_dir, Self::VAD).join(Self::VAD_FILE);
        if p.is_file() { Some(p) } else { None }
    }
}
