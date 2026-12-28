// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

pub mod balance;
pub mod fake;
pub mod real;
pub mod residency;

use std::path::Path;

use br_contracts::{
    BenchResult, CpuThreadsBench, NsfwScores, OcrResult, TranscribeResult, WorkerHello,
};

use crate::hosting::WorkerSettings;
use crate::protocol::WorkerError;

pub use fake::FakeEngine;
pub use real::RealEngine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Query,
    Document,
}

#[derive(Debug, Clone, Copy)]
pub struct ImageInput<'a> {
    pub format: &'a str,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub bytes: &'a [u8],
}

#[derive(Debug, Clone)]
pub struct ImageEmbedding {
    pub vector: Option<Vec<f32>>,
    pub dropped: Option<String>,
    pub nsfw_scores: Option<NsfwScores>,
}

#[derive(Debug, Clone, Copy)]
pub struct NsfwVerdict {
    pub dropped: bool,
    pub scores: Option<NsfwScores>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedderIdentity {
    pub model: String,
    pub revision: String,
    pub index_version: Option<i32>,
    pub device: String,
}

pub trait IWorkerEngine: Sync {
    fn hello(&self, dim: i32) -> Result<WorkerHello, WorkerError>;

    fn embed_image(
        &self,
        image: &ImageInput<'_>,
        nsfw_threshold: Option<f64>,
    ) -> Result<ImageEmbedding, WorkerError>;

    fn nsfw_check(
        &self,
        image: &ImageInput<'_>,
        threshold: f64,
    ) -> Result<NsfwVerdict, WorkerError>;

    fn embed_text(&self, text: &str, kind: TextKind) -> Result<Vec<f32>, WorkerError>;

    fn embed_words_if_loaded(&self, text: &str) -> Result<Option<Vec<f32>>, WorkerError> {
        if text.is_empty() {
            return Ok(Some(Vec::new()));
        }
        self.embed_text(text, TextKind::Query).map(Some)
    }

    fn transcribe(
        &self,
        pcm_16k_mono: &[f32],
        source: &str,
        language: &str,
    ) -> Result<TranscribeResult, WorkerError>;

    fn bench(&self) -> Result<BenchResult, WorkerError>;

    fn bench_with_options(
        &self,
        setup: bool,
        mut on_partial: Option<&mut dyn FnMut(&BenchResult)>,
    ) -> Result<BenchResult, WorkerError> {
        let _ = setup;
        let res = self.bench()?;
        if let Some(cb) = on_partial.as_mut() {
            cb(&res);
        }
        Ok(res)
    }

    fn bench_threads(&self) -> Result<Option<CpuThreadsBench>, WorkerError> {
        Ok(None)
    }

    fn fallbacks(&self) -> Option<br_contracts::WorkerFallbacks> {
        None
    }

    fn set_placement(&self, _placement: &br_contracts::Placement) -> Result<(), WorkerError> {
        Ok(())
    }

    fn placement_report(&self, _with_runs: bool) -> Option<br_contracts::PlacementReport> {
        None
    }

    fn ocr(&self, image: &ImageInput<'_>, entities: bool) -> Result<OcrResult, WorkerError>;

    fn embedder(&self) -> Option<EmbedderIdentity> {
        None
    }

    fn loading(&self) -> bool {
        false
    }
}

pub struct EngineFactory;

impl EngineFactory {
    pub fn create(settings: &WorkerSettings, home: &Path) -> Box<dyn IWorkerEngine> {
        if settings.fake {
            Box::new(FakeEngine)
        } else {
            Box::new(RealEngine::new(settings.clone(), home.to_path_buf()))
        }
    }
}
