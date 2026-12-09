// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Typed worker operations on top of [`WorkerSupervisor`] (`WorkerClient.cs`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use br_contracts::{
    BenchResult, BinaryFrame, CpuThreadsBench, NsfwScores, OcrResult, TranscribeResult,
    WorkerRequest,
};
use br_core::{CancelToken, EmbedError, QueryEmbedder};
use zeroize::Zeroize;

use crate::worker::worker_connection::{WorkerError, WorkerLane, WorkerReply};
use crate::worker::worker_supervisor::WorkerSupervisor;

#[derive(Debug, Clone)]
pub struct ImageEmbedResult {
    pub vector: Option<Vec<f32>>,
    pub dropped_nsfw: bool,
    /// 0.4.6 P5 / X1f: the scores behind an NSFW gate decision, when the worker sent them.
    pub nsfw_scores: Option<NsfwScores>,
    pub ms: f64,
    pub model: Option<String>,
    pub revision: Option<String>,
}

/// 0.4.6 X1f: reply from `nsfw_check` (explicit-image filter without image embedding).
#[derive(Debug, Clone)]
pub struct NsfwVerdict {
    pub dropped: bool,
    pub scores: Option<NsfwScores>,
}

#[derive(Debug, Clone)]
pub struct TextEmbedResult {
    pub vector: Vec<f32>,
    pub model: Option<String>,
    pub revision: Option<String>,
}

fn image_format(mime: &str) -> Result<&'static str, WorkerError> {
    match mime {
        "image/webp" => Ok("webp"),
        "image/jpeg" => Ok("jpeg"),
        "image/png" => Ok("png"),
        _ => Err(WorkerError::Reply("Unsupported image type.".to_string())),
    }
}

fn image_embed_result(reply: WorkerReply) -> ImageEmbedResult {
    if reply.header.dropped.as_deref() == Some("nsfw") {
        return ImageEmbedResult {
            vector: None,
            dropped_nsfw: true,
            nsfw_scores: reply.header.nsfw_scores,
            ms: reply.header.ms.unwrap_or(0.0),
            model: None,
            revision: None,
        };
    }
    ImageEmbedResult {
        vector: Some(BinaryFrame::bytes_to_floats(&reply.payload)),
        dropped_nsfw: false,
        nsfw_scores: reply.header.nsfw_scores,
        ms: reply.header.ms.unwrap_or(0.0),
        model: reply.header.model,
        revision: reply.header.revision,
    }
}

/// 0.4.4 hotfix2 (user rule: screen reads first, then Whisper): the worker answers one request
/// at a time, so a transcription sent while a screen read waits runs first and the read (and the
/// replay's text masks) wait behind it. Transcriptions wait here while a screen read is waiting
/// or running, at most [`Self::MAX_WAIT`], so speech is still transcribed on a busy screen.
pub struct ScreenReadsFirst {
    reads: Mutex<usize>,
    cv: Condvar,
}

impl Default for ScreenReadsFirst {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenReadsFirst {
    pub const MAX_WAIT: Duration = Duration::from_secs(30);
    const POLL: Duration = Duration::from_millis(100);

    pub fn new() -> Self {
        Self {
            reads: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    /// Marks a screen read as waiting or running until the guard drops.
    pub fn read(&self) -> ScreenReadGuard<'_> {
        *self.reads.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        ScreenReadGuard { gate: self }
    }

    pub fn reads(&self) -> usize {
        *self.reads.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until no screen read is waiting or running, `max_wait` passed, or `ct` fired.
    /// Returns false only when `ct` fired.
    pub fn wait_for_reads(&self, max_wait: Duration, ct: &CancelToken) -> bool {
        let until = Instant::now() + max_wait;
        let mut n = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        while *n > 0 {
            if ct.is_cancelled() {
                return false;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            n = self
                .cv
                .wait_timeout(n, left.min(Self::POLL))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        !ct.is_cancelled()
    }
}

pub struct ScreenReadGuard<'a> {
    gate: &'a ScreenReadsFirst,
}

impl Drop for ScreenReadGuard<'_> {
    fn drop(&mut self) {
        let mut n = self.gate.reads.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        self.gate.cv.notify_all();
    }
}

/// 0.4.6 P2: counts one call waiting or running in its lane until dropped.
struct LaneGuard<'a> {
    counter: &'a AtomicUsize,
}

impl Drop for LaneGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Typed worker operations on top of [`WorkerSupervisor`]. Starts the worker on demand.
pub struct WorkerClient {
    supervisor: Arc<WorkerSupervisor>,
    screen_reads: ScreenReadsFirst,
    /// 0.4.6 P2: calls per [`WorkerLane`] between `call` start and reply.
    lanes_waiting: [AtomicUsize; WorkerLane::COUNT],
}

impl WorkerClient {
    pub fn new(supervisor: Arc<WorkerSupervisor>) -> Self {
        Self {
            supervisor,
            screen_reads: ScreenReadsFirst::new(),
            lanes_waiting: Default::default(),
        }
    }

    /// 0.4.6 P2: calls currently waiting or running in `lane`.
    pub fn lane_waiting(&self, lane: WorkerLane) -> usize {
        self.lanes_waiting[lane.index()].load(Ordering::Acquire)
    }

    /// 0.4.6 P2: a keyframe (or fresh capture) request is waiting or running. Backlog work
    /// (stale embeds, reindex OCR) holds off while this is true.
    pub fn keyframe_waiting(&self) -> bool {
        self.lane_waiting(WorkerLane::Keyframe) > 0
    }

    pub fn supervisor(&self) -> &Arc<WorkerSupervisor> {
        &self.supervisor
    }

    fn call(
        &self,
        req: WorkerRequest,
        payload: &[u8],
        ct: &CancelToken,
        lane: WorkerLane,
    ) -> Result<WorkerReply, WorkerError> {
        let counter = &self.lanes_waiting[lane.index()];
        counter.fetch_add(1, Ordering::AcqRel);
        let _lane = LaneGuard { counter };
        let conn = self.supervisor.ensure(ct)?;
        let reply = conn.send_in(req, payload, ct, lane)?;
        if !reply.header.ok {
            return Err(WorkerError::Reply(
                reply
                    .header
                    .error
                    .unwrap_or_else(|| "Internal error.".to_string()),
            ));
        }
        self.supervisor.mark_healthy();
        self.supervisor.note_embedder(&reply.header);
        Ok(reply)
    }

    pub fn prewarm(&self, ct: &CancelToken) -> Result<(), WorkerError> {
        let _ = self.supervisor.ensure(ct)?;
        Ok(())
    }

    pub fn embed_image(
        &self,
        image: &[u8],
        mime: &str,
        nsfw_threshold: Option<f64>,
        ct: &CancelToken,
    ) -> Result<ImageEmbedResult, WorkerError> {
        self.embed_image_in(image, mime, nsfw_threshold, WorkerLane::Normal, ct)
    }

    /// 0.4.6 P2: [`Self::embed_image`] in `lane`.
    pub fn embed_image_in(
        &self,
        image: &[u8],
        mime: &str,
        nsfw_threshold: Option<f64>,
        lane: WorkerLane,
        ct: &CancelToken,
    ) -> Result<ImageEmbedResult, WorkerError> {
        let format = image_format(mime)?;
        let req = WorkerRequest {
            id: 0,
            op: "embed_image".to_string(),
            format: Some(format.to_string()),
            nsfw: nsfw_threshold,
            ..Default::default()
        };
        let reply = self.call(req, image, ct, lane)?;
        Ok(image_embed_result(reply))
    }

    pub fn embed_bgra(
        &self,
        bgra: &[u8],
        dims: (i32, i32),
        nsfw_threshold: Option<f64>,
        ct: &CancelToken,
    ) -> Result<ImageEmbedResult, WorkerError> {
        self.embed_bgra_in(bgra, dims, nsfw_threshold, WorkerLane::Normal, ct)
    }

    /// 0.4.6 P2: [`Self::embed_bgra`] in `lane`.
    pub fn embed_bgra_in(
        &self,
        bgra: &[u8],
        dims: (i32, i32),
        nsfw_threshold: Option<f64>,
        lane: WorkerLane,
        ct: &CancelToken,
    ) -> Result<ImageEmbedResult, WorkerError> {
        let (width, height) = dims;
        let req = WorkerRequest {
            id: 0,
            op: "embed_image".to_string(),
            format: Some("bgra8".to_string()),
            width: Some(width),
            height: Some(height),
            stride: Some(width * 4),
            nsfw: nsfw_threshold,
            ..Default::default()
        };
        let reply = self.call(req, bgra, ct, lane)?;
        Ok(image_embed_result(reply))
    }

    /// 0.4.6 X1f: run the explicit-image filter on an encoded image without computing an embedding.
    pub fn nsfw_check(
        &self,
        image: &[u8],
        mime: &str,
        threshold: f64,
        ct: &CancelToken,
    ) -> Result<NsfwVerdict, WorkerError> {
        self.nsfw_check_in(image, mime, threshold, WorkerLane::Normal, ct)
    }

    /// 0.4.6 X1f: [`Self::nsfw_check`] in `lane`.
    pub fn nsfw_check_in(
        &self,
        image: &[u8],
        mime: &str,
        threshold: f64,
        lane: WorkerLane,
        ct: &CancelToken,
    ) -> Result<NsfwVerdict, WorkerError> {
        let format = image_format(mime)?;
        let req = WorkerRequest {
            id: 0,
            op: "nsfw_check".to_string(),
            format: Some(format.to_string()),
            nsfw: Some(threshold),
            ..Default::default()
        };
        let reply = self.call(req, image, ct, lane)?;
        Ok(NsfwVerdict {
            dropped: reply.header.dropped.as_deref() == Some("nsfw"),
            scores: reply.header.nsfw_scores,
        })
    }

    /// 0.4.6 X1f: [`Self::nsfw_check`] for decoded BGRA pixels in `lane`.
    pub fn nsfw_check_bgra_in(
        &self,
        bgra: &[u8],
        dims: (i32, i32),
        threshold: f64,
        lane: WorkerLane,
        ct: &CancelToken,
    ) -> Result<NsfwVerdict, WorkerError> {
        let (width, height) = dims;
        let req = WorkerRequest {
            id: 0,
            op: "nsfw_check".to_string(),
            format: Some("bgra8".to_string()),
            width: Some(width),
            height: Some(height),
            stride: Some(width * 4),
            nsfw: Some(threshold),
            ..Default::default()
        };
        let reply = self.call(req, bgra, ct, lane)?;
        Ok(NsfwVerdict {
            dropped: reply.header.dropped.as_deref() == Some("nsfw"),
            scores: reply.header.nsfw_scores,
        })
    }

    pub fn embed_text(
        &self,
        text: &str,
        kind: &str,
        ct: &CancelToken,
    ) -> Result<Vec<f32>, WorkerError> {
        Ok(self.embed_text_labelled(text, kind, ct)?.vector)
    }

    pub fn embed_text_labelled(
        &self,
        text: &str,
        kind: &str,
        ct: &CancelToken,
    ) -> Result<TextEmbedResult, WorkerError> {
        let lane = if kind == "query" {
            WorkerLane::Query
        } else {
            WorkerLane::Normal
        };
        self.embed_text_in(text, kind, lane, ct)
    }

    /// 0.4.6 P2: [`Self::embed_text_labelled`] in `lane` (the scheduler: fresh -> Keyframe,
    /// stale -> Backlog).
    pub fn embed_text_in(
        &self,
        text: &str,
        kind: &str,
        lane: WorkerLane,
        ct: &CancelToken,
    ) -> Result<TextEmbedResult, WorkerError> {
        let req = WorkerRequest {
            id: 0,
            op: "embed_text".to_string(),
            text: Some(text.to_string()),
            kind: Some(kind.to_string()),
            ..Default::default()
        };
        let reply = self.call(req, &[], ct, lane)?;
        Ok(TextEmbedResult {
            vector: BinaryFrame::bytes_to_floats(&reply.payload),
            model: reply.header.model,
            revision: reply.header.revision,
        })
    }

    pub fn transcribe(
        &self,
        pcm_16k_mono: &[f32],
        source: &str,
        language: &str,
        ct: &CancelToken,
    ) -> Result<TranscribeResult, WorkerError> {
        if !self
            .screen_reads
            .wait_for_reads(ScreenReadsFirst::MAX_WAIT, ct)
        {
            return Err(WorkerError::Cancelled);
        }
        let mut bytes = BinaryFrame::floats_to_bytes(pcm_16k_mono);
        let req = WorkerRequest {
            id: 0,
            op: "transcribe".to_string(),
            sample_rate: Some(16_000),
            channels: Some(1),
            format: Some("f32".to_string()),
            source: Some(source.to_string()),
            language: Some(language.to_string()),
            ..Default::default()
        };
        let res = self.call(req, &bytes, ct, WorkerLane::Normal);
        bytes.zeroize();
        let reply = res?;
        reply
            .header
            .transcript
            .ok_or_else(|| WorkerError::Transport("Internal error.".to_string()))
    }

    pub fn ocr(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        self.ocr_in(bgra, width, height, stride, entities, WorkerLane::Normal, ct)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ocr_in(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        lane: WorkerLane,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        self.ocr_in_with_limits(
            bgra, width, height, stride, entities, lane, None, None, None, ct,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ocr_in_with_limits(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        lane: WorkerLane,
        retry_boxes: Option<u32>,
        max_explore: Option<u32>,
        recogniser_unload_s: Option<u64>,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        let req = WorkerRequest {
            id: 0,
            op: "ocr".to_string(),
            format: Some("bgra8".to_string()),
            width: Some(width),
            height: Some(height),
            stride: Some(stride),
            entities: if entities { Some(true) } else { None },
            retry_boxes,
            max_explore,
            recogniser_unload_s,
            ..Default::default()
        };
        let _read = self.screen_reads.read();
        let reply = self.call(req, bgra, ct, lane)?;
        reply
            .header
            .ocr
            .ok_or_else(|| WorkerError::Transport("Internal error.".to_string()))
    }

    /// Cancelling a bench aborts the worker without backoff so it does not block subsequent embeds.
    pub fn bench(&self, ct: &CancelToken) -> Result<BenchResult, WorkerError> {
        let conn = self.supervisor.ensure(ct)?;
        let bench_req = WorkerRequest {
            id: 0,
            op: "bench".to_string(),
            ..Default::default()
        };
        let reply = match conn.send(bench_req, &[], ct, false) {
            Ok(r) => r,
            Err(WorkerError::Cancelled) if ct.is_cancelled() => {
                self.supervisor.abort(&conn, "bench cancelled");
                return Err(WorkerError::Cancelled);
            }
            Err(e) => return Err(e),
        };
        if !reply.header.ok {
            return Err(WorkerError::Reply(
                reply
                    .header
                    .error
                    .unwrap_or_else(|| "Internal error.".to_string()),
            ));
        }
        self.supervisor.mark_healthy();
        self.supervisor.note_embedder(&reply.header);
        reply
            .header
            .bench
            .ok_or_else(|| WorkerError::Transport("Internal error.".to_string()))
    }

    /// 0.4.5 `benchThreads`: the worker times CPU embedding at a few thread counts and keeps
    /// Auto's pick. `None` on a hybrid CPU or when nothing was timed. Cancelling aborts the worker
    /// as [`Self::bench`] does.
    pub fn bench_threads(&self, ct: &CancelToken) -> Result<Option<CpuThreadsBench>, WorkerError> {
        let conn = self.supervisor.ensure(ct)?;
        let req = WorkerRequest {
            id: 0,
            op: "benchThreads".to_string(),
            ..Default::default()
        };
        let reply = match conn.send(req, &[], ct, false) {
            Ok(r) => r,
            Err(WorkerError::Cancelled) if ct.is_cancelled() => {
                self.supervisor.abort(&conn, "bench cancelled");
                return Err(WorkerError::Cancelled);
            }
            Err(e) => return Err(e),
        };
        if !reply.header.ok {
            return Err(WorkerError::Reply(
                reply
                    .header
                    .error
                    .unwrap_or_else(|| "Internal error.".to_string()),
            ));
        }
        self.supervisor.mark_healthy();
        Ok(reply.header.cpu_threads)
    }
}

/// Implements `br_core::QueryEmbedder` by calling `WorkerClient::embed_text(..., "query")`.
pub struct QueryEmbedderImpl {
    worker: Arc<WorkerClient>,
}

impl QueryEmbedderImpl {
    pub fn new(worker: Arc<WorkerClient>) -> Self {
        Self { worker }
    }
}

impl QueryEmbedder for QueryEmbedderImpl {
    fn embed_query(&self, text: &str, ct: &CancelToken) -> Result<Vec<f32>, EmbedError> {
        self.worker
            .embed_text(text, "query", ct)
            .map_err(|e| match e {
                WorkerError::Cancelled => EmbedError::Cancelled,
                other => EmbedError::Failed(other.message().to_string()),
            })
    }

    fn warm(&self) -> bool {
        self.worker.supervisor().is_running()
    }
}
