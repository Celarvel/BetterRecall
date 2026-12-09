// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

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

/// Decoded request image before preprocessing. Bytes are the request payload.
#[derive(Debug, Clone, Copy)]
pub struct ImageInput<'a> {
    pub format: &'a str,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub bytes: &'a [u8],
}

/// Vector at the model's native dimension (768). `None` when the NSFW gate dropped the image.
#[derive(Debug, Clone)]
pub struct ImageEmbedding {
    pub vector: Option<Vec<f32>>,
    pub dropped: Option<String>,
    /// 0.4.6 X1e: scores when the NSFW gate ran; `None` otherwise.
    pub nsfw_scores: Option<NsfwScores>,
}

/// Result of `nsfw_check` (never carries an embedding vector).
#[derive(Debug, Clone, Copy)]
pub struct NsfwVerdict {
    pub dropped: bool,
    pub scores: Option<NsfwScores>,
}

/// Identity of the embedder that served a request (sweep 4 A-M3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedderIdentity {
    pub model: String,
    pub revision: String,
    pub device: String,
}

/// Inference interface used by `RequestHandler`. Calls are serialized by `WorkerLoop`.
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

    fn transcribe(
        &self,
        pcm_16k_mono: &[f32],
        source: &str,
        language: &str,
    ) -> Result<TranscribeResult, WorkerError>;

    fn bench(&self) -> Result<BenchResult, WorkerError>;

    /// 0.4.6 C7b: Setup benchmark mode — when `setup` is true, measures only the allowed
    /// devices (skips report-only devices), and invokes `on_partial` after each device outcome.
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

    /// 0.4.5 `benchThreads`: times CPU embedding at a few thread counts on a CPU without
    /// efficiency cores and stores Auto's pick. `None` where it does not apply (hybrid CPU, fake
    /// engine, nothing timed).
    fn bench_threads(&self) -> Result<Option<CpuThreadsBench>, WorkerError> {
        Ok(None)
    }

    fn ocr(&self, image: &ImageInput<'_>, entities: bool) -> Result<OcrResult, WorkerError>;

    fn ocr_with_limits(
        &self,
        image: &ImageInput<'_>,
        entities: bool,
        _retry_boxes: Option<u32>,
        _max_explore: Option<u32>,
        _recogniser_unload_s: Option<u64>,
    ) -> Result<OcrResult, WorkerError> {
        self.ocr(image, entities)
    }

    fn embedder(&self) -> Option<EmbedderIdentity> {
        None
    }

    /// True while models hello started are still loading in the background (0.4.4).
    fn loading(&self) -> bool {
        false
    }
}

/// Factory returning `FakeEngine` when `settings.fake` is true, else `RealEngine`.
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
