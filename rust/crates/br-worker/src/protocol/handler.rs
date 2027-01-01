// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use br_contracts::{BinaryFrame, WhisperLanguages, WorkerRequest, WorkerResponse};

use crate::engine::{IWorkerEngine, ImageInput, TextKind};
use crate::hosting::{Log, WorkerSettings};
use crate::protocol::errors::{WorkerError, WorkerErrors};
use crate::vectors::VectorMath;

#[derive(Debug, Clone)]
pub struct WorkerReply {
    pub header: WorkerResponse,
    pub payload: Vec<u8>,
    pub shutdown: bool,
}

pub struct RequestHandler<'a> {
    engine: &'a dyn IWorkerEngine,
    settings: Box<dyn Fn() -> WorkerSettings + Send + Sync + 'a>,
    missing_logged: Mutex<HashSet<String>>,
    fallbacks_sent: std::sync::atomic::AtomicU64,
    placement_sent: std::sync::atomic::AtomicU64,
    runs_sent: Mutex<Option<Instant>>,
}

const RUNS_EVERY: Duration = Duration::from_secs(5);

impl<'a> RequestHandler<'a> {
    pub const IMAGE_FORMATS: [&'static str; 4] = ["webp", "jpeg", "png", "bgra8"];
    pub const MAX_IMAGE_SIDE: i32 = 16_384;

    pub fn new<F>(engine: &'a dyn IWorkerEngine, settings: F) -> Self
    where
        F: Fn() -> WorkerSettings + Send + Sync + 'a,
    {
        Self {
            engine,
            settings: Box::new(settings),
            missing_logged: Mutex::new(HashSet::new()),
            fallbacks_sent: std::sync::atomic::AtomicU64::new(u64::MAX),
            placement_sent: std::sync::atomic::AtomicU64::new(0),
            runs_sent: Mutex::new(None),
        }
    }

    pub fn engine_loading(&self) -> bool {
        self.engine.loading()
    }

    pub fn handle(&self, header_bytes: &[u8], payload: &[u8]) -> WorkerReply {
        let mut reply = self.handle_inner(header_bytes, payload);
        if let Some(fb_gen) = self.attach_fallbacks(&mut reply.header) {
            self.mark_fallbacks_sent(fb_gen);
        }
        if let Some(seq) = self.attach_placement(&mut reply.header, reply.shutdown) {
            self.mark_placement_sent(seq);
        }
        reply
    }

    pub fn handle_raw(&self, header_bytes: &[u8], payload: &[u8]) -> WorkerReply {
        self.handle_inner(header_bytes, payload)
    }

    pub fn attach_fallbacks(&self, header: &mut WorkerResponse) -> Option<u64> {
        let f = self.engine.fallbacks()?;
        let prev = self
            .fallbacks_sent
            .load(std::sync::atomic::Ordering::Acquire);
        if prev != u64::MAX && f.generation <= prev {
            return None;
        }
        let fb_gen = f.generation;
        header.fallbacks = Some(f);
        Some(fb_gen)
    }

    pub fn mark_fallbacks_sent(&self, fb_gen: u64) {
        self.fallbacks_sent
            .store(fb_gen, std::sync::atomic::Ordering::Release);
    }

    pub fn attach_placement(&self, header: &mut WorkerResponse, last: bool) -> Option<u64> {
        let mut runs_sent = self.runs_sent.lock().unwrap_or_else(|e| e.into_inner());
        let runs_due = last || runs_sent.is_none_or(|at| at.elapsed() >= RUNS_EVERY);
        let r = self.engine.placement_report(runs_due)?;
        if r.runs.is_some() {
            *runs_sent = Some(Instant::now());
        } else if r.sequence <= self.placement_sent.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        let seq = r.sequence;
        header.placement = Some(r);
        Some(seq)
    }

    pub fn mark_placement_sent(&self, seq: u64) {
        self.placement_sent
            .store(seq, std::sync::atomic::Ordering::Release);
    }

    fn handle_inner(&self, header_bytes: &[u8], payload: &[u8]) -> WorkerReply {
        let req: WorkerRequest = match serde_json::from_slice(header_bytes) {
            Ok(r) => r,
            Err(_) => {
                return fail(
                    Self::try_read_id(header_bytes),
                    WorkerErrors::BAD_REQUEST,
                    "header json",
                );
            }
        };
        if req.op.is_empty() {
            return fail(
                Self::try_read_id(header_bytes),
                WorkerErrors::BAD_REQUEST,
                "no op",
            );
        }

        let sw = Instant::now();
        let result = crate::memory::op_scope(|| self.dispatch(&req, payload, sw));
        match result {
            Ok(reply) => {
                Log::debug(&format!(
                    "op={} id={} ok={} in={}B ms={:.1}",
                    req.op,
                    req.id,
                    reply.header.ok,
                    payload.len(),
                    sw.elapsed().as_secs_f64() * 1000.0
                ));
                reply
            }
            Err(WorkerError::Internal(msg)) => {
                Log::error(&format!("op={} id={} internal: {msg}", req.op, req.id));
                WorkerReply {
                    header: WorkerResponse::err(req.id, WorkerErrors::INTERNAL),
                    payload: Vec::new(),
                    shutdown: false,
                }
            }
            Err(e) => {
                let wire = e.wire_message();
                if self.should_log_failure(&req.op, &wire) {
                    let suffix = e
                        .bad_request_why()
                        .map(|w| format!(" ({w})"))
                        .unwrap_or_default();
                    Log::info(&format!(
                        "op={} id={} failed: {wire}{suffix}",
                        req.op, req.id
                    ));
                }
                WorkerReply {
                    header: WorkerResponse::err(req.id, wire),
                    payload: Vec::new(),
                    shutdown: false,
                }
            }
        }
    }

    pub fn should_log_failure(&self, op: &str, message: &str) -> bool {
        if !message.starts_with("Model not installed") {
            return true;
        }
        let mut set = self.missing_logged.lock().expect("missing_logged lock");
        set.insert(format!("{op}|{message}"))
    }

    fn dispatch(
        &self,
        r: &WorkerRequest,
        payload: &[u8],
        sw: Instant,
    ) -> Result<WorkerReply, WorkerError> {
        let s = (self.settings)();
        match r.op.as_str() {
            "hello" => {
                let mut resp = WorkerResponse::ok(r.id);
                let mut hello = self.engine.hello(s.dim)?;
                hello.lanes = Some(br_contracts::worker_lanes::PARALLEL_LANES);
                resp.hello = Some(hello);
                Ok(WorkerReply {
                    header: resp,
                    payload: Vec::new(),
                    shutdown: false,
                })
            }
            "embed_image" => {
                let image = Self::validate_image(r, payload)?;
                if let Some(t) = r.nsfw
                    && (t.is_nan() || t <= 0.0 || t > 1.0)
                {
                    return Err(WorkerError::bad_request("nsfw range"));
                }
                let result = self.engine.embed_image(&image, r.nsfw)?;
                if let Some(dropped) = result.dropped {
                    let mut resp = WorkerResponse::ok(r.id);
                    resp.ms = Some(ms(sw));
                    resp.dropped = Some(dropped);
                    resp.nsfw_scores = result.nsfw_scores;
                    return Ok(WorkerReply {
                        header: self.served(resp),
                        payload: Vec::new(),
                        shutdown: false,
                    });
                }
                let vec_full = result.vector.unwrap_or_default();
                let v = finish(&vec_full, s.dim)?;
                let mut resp = WorkerResponse::ok(r.id);
                resp.dim = Some(v.len() as i32);
                resp.ms = Some(ms(sw));
                resp.nsfw_scores = result.nsfw_scores;
                Ok(WorkerReply {
                    header: self.served(resp),
                    payload: BinaryFrame::floats_to_bytes(&v),
                    shutdown: false,
                })
            }
            "nsfw_check" => {
                let image = Self::validate_image(r, payload)?;
                let Some(t) = r.nsfw else {
                    return Err(WorkerError::bad_request("nsfw threshold missing"));
                };
                if t.is_nan() || t <= 0.0 || t > 1.0 {
                    return Err(WorkerError::bad_request("nsfw range"));
                }
                let verdict = self.engine.nsfw_check(&image, t)?;
                let mut resp = WorkerResponse::ok(r.id);
                resp.ms = Some(ms(sw));
                resp.nsfw_scores = verdict.scores;
                if verdict.dropped {
                    resp.dropped = Some("nsfw".to_string());
                }
                Ok(WorkerReply {
                    header: self.served(resp),
                    payload: Vec::new(),
                    shutdown: false,
                })
            }
            "embed_text" => {
                let text = r
                    .text
                    .as_deref()
                    .ok_or_else(|| WorkerError::bad_request("text missing"))?;
                if r.kind.as_deref() == Some(br_contracts::KIND_QUERY_IF_LOADED) {
                    let mut resp = WorkerResponse::ok(r.id);
                    let v = match self.engine.embed_words_if_loaded(text)? {
                        Some(full) if full.is_empty() => full,
                        Some(full) => finish(&full, s.dim)?,
                        None => {
                            resp.dropped = Some(br_contracts::DROPPED_NOT_LOADED.to_string());
                            Vec::new()
                        }
                    };
                    resp.ms = Some(ms(sw));
                    return Ok(WorkerReply {
                        header: self.served(resp),
                        payload: BinaryFrame::floats_to_bytes(&v),
                        shutdown: false,
                    });
                }
                let kind = match r.kind.as_deref() {
                    Some("query") => TextKind::Query,
                    Some("document") => TextKind::Document,
                    _ => return Err(WorkerError::bad_request("kind")),
                };
                let full = self.engine.embed_text(text, kind)?;
                let v = finish(&full, s.dim)?;
                let mut resp = WorkerResponse::ok(r.id);
                resp.dim = Some(v.len() as i32);
                resp.ms = Some(ms(sw));
                Ok(WorkerReply {
                    header: self.served(resp),
                    payload: BinaryFrame::floats_to_bytes(&v),
                    shutdown: false,
                })
            }
            "transcribe" => {
                if r.sample_rate != Some(16_000)
                    || r.channels != Some(1)
                    || r.format.as_deref() != Some("f32")
                {
                    return Err(WorkerError::bad_request("audio format"));
                }
                let source = match r.source.as_deref() {
                    Some(src @ ("system" | "mic")) => src,
                    _ => return Err(WorkerError::bad_request("source")),
                };
                if payload.is_empty() || !payload.len().is_multiple_of(4) {
                    return Err(WorkerError::bad_request("pcm length"));
                }
                let lang = match r.language.as_deref() {
                    Some(l) if !l.trim().is_empty() => l.trim().to_ascii_lowercase(),
                    _ => s.audio_language.clone(),
                };
                if !Self::is_language(&lang) {
                    return Err(WorkerError::bad_request("language"));
                }
                let mut pcm = crate::ZeroOnDrop::new(Vec::with_capacity(payload.len() / 4));
                for chunk in payload.as_chunks::<4>().0 {
                    let x = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    if !x.is_finite() {
                        return Err(WorkerError::bad_request("pcm not finite"));
                    }
                    pcm.push(x);
                }
                let t = self.engine.transcribe(&pcm, source, &lang)?;
                let mut resp = WorkerResponse::ok(r.id);
                resp.ms = Some(ms(sw));
                resp.transcript = Some(t);
                Ok(WorkerReply {
                    header: resp,
                    payload: Vec::new(),
                    shutdown: false,
                })
            }
            br_contracts::explicit_text::OP => {
                let text = r.text.as_deref().ok_or_else(|| WorkerError::bad_request("text missing"))?;
                let items = serde_json::from_str::<Vec<br_contracts::explicit_text::ExplicitItem>>(text)
                    .map_err(|_| WorkerError::bad_request("text"))?;
                let scores = self.engine.explicit_text(&items)?;
                let mut resp = WorkerResponse::ok(r.id);
                resp.ms = Some(ms(sw));
                if scores.is_none() {
                    resp.dropped = Some(br_contracts::DROPPED_NOT_LOADED.to_string());
                }
                Ok(WorkerReply {
                    header: resp,
                    payload: BinaryFrame::floats_to_bytes(&scores.unwrap_or_default()),
                    shutdown: false,
                })
            }
            "ocr" => {
                let image = Self::validate_image(r, payload)?;
                let mut result = self.engine.ocr(&image, r.entities == Some(true))?;
                result.ms = ms(sw);
                let mut resp = WorkerResponse::ok(r.id);
                resp.ms = Some(ms(sw));
                resp.ocr = Some(result);
                Ok(WorkerReply {
                    header: resp,
                    payload: Vec::new(),
                    shutdown: false,
                })
            }
            "bench" | "benchThreads" => Ok(WorkerReply {
                header: WorkerResponse::err(r.id, br_contracts::BENCH_REMOVED),
                payload: Vec::new(),
                shutdown: false,
            }),
            br_contracts::placement::PLACEMENT_OP => {
                let p = r
                    .placement
                    .as_ref()
                    .ok_or_else(|| WorkerError::bad_request("placement missing"))?;
                self.engine.set_placement(p)?;
                Ok(WorkerReply {
                    header: WorkerResponse::ok(r.id),
                    payload: Vec::new(),
                    shutdown: false,
                })
            }
            "shutdown" => Ok(WorkerReply {
                header: WorkerResponse::ok(r.id),
                payload: Vec::new(),
                shutdown: true,
            }),
            _ => Err(WorkerError::bad_request("op")),
        }
    }

    fn served(&self, mut r: WorkerResponse) -> WorkerResponse {
        if let Some(e) = self.engine.embedder() {
            r.model = Some(e.model);
            r.revision = Some(e.revision);
            r.index_version = e.index_version;
            r.device = Some(e.device);
        }
        r
    }

    pub fn validate_image<'p>(
        r: &WorkerRequest,
        payload: &'p [u8],
    ) -> Result<ImageInput<'p>, WorkerError> {
        let Some(ref fmt) = r.format else {
            return Err(WorkerError::bad_request("format"));
        };
        if !Self::IMAGE_FORMATS.contains(&fmt.as_str()) {
            return Err(WorkerError::bad_request("format"));
        }
        if payload.is_empty() {
            return Err(WorkerError::bad_request("empty image"));
        }
        if fmt == "bgra8" {
            let (Some(w), Some(h), Some(stride)) = (r.width, r.height, r.stride) else {
                return Err(WorkerError::bad_request("bgra8 shape"));
            };
            if w <= 0 || h <= 0 || w > Self::MAX_IMAGE_SIDE || h > Self::MAX_IMAGE_SIDE {
                return Err(WorkerError::bad_request("bgra8 size"));
            }
            if (stride as i64) < (w as i64) * 4 {
                return Err(WorkerError::bad_request("stride"));
            }
            let need = (stride as i64) * (h as i64 - 1) + (w as i64) * 4;
            if (payload.len() as i64) < need {
                return Err(WorkerError::bad_request("bgra8 payload"));
            }
            return Ok(ImageInput {
                format: "bgra8",
                width: w,
                height: h,
                stride,
                bytes: payload,
            });
        }
        let fmt_static = Self::IMAGE_FORMATS
            .iter()
            .copied()
            .find(|&f| f == fmt)
            .unwrap_or("png");
        Ok(ImageInput {
            format: fmt_static,
            width: r.width.unwrap_or(0),
            height: r.height.unwrap_or(0),
            stride: 0,
            bytes: payload,
        })
    }

    pub fn is_language(lang: &str) -> bool {
        WhisperLanguages::is_valid(lang)
    }

    pub fn try_read_id(header: &[u8]) -> i64 {
        let mut p = 0usize;
        skip_ws(header, &mut p);
        if header.get(p) != Some(&b'{') {
            return 0;
        }
        p += 1;
        loop {
            skip_ws(header, &mut p);
            if p >= header.len() || header[p] == b'}' {
                return 0;
            }
            if header[p] == b',' {
                p += 1;
                continue;
            }
            let Some(key) = read_json_string(header, &mut p) else {
                return 0;
            };
            skip_ws(header, &mut p);
            if header.get(p) != Some(&b':') {
                return 0;
            }
            p += 1;
            skip_ws(header, &mut p);
            if key == "id" {
                return read_json_i64(header, &mut p).unwrap_or(0);
            }
            if !skip_json_value(header, &mut p) {
                return 0;
            }
        }
    }
}

fn finish(full: &[f32], dim: i32) -> Result<Vec<f32>, WorkerError> {
    if VectorMath::has_non_finite(full) {
        return Err(WorkerError::DeviceFailed(
            "model output contains NaN".to_string(),
        ));
    }
    if dim <= 0 || (full.len() as i32) < dim {
        return Err(WorkerError::DeviceFailed(format!(
            "model dimension {} below index.dim {dim}",
            full.len()
        )));
    }
    VectorMath::matryoshka(full, dim as usize).map_err(WorkerError::DeviceFailed)
}

fn ms(sw: Instant) -> f64 {
    let raw = sw.elapsed().as_secs_f64() * 1000.0;
    (raw * 100.0).round() / 100.0
}

fn fail(id: i64, error: &str, why: &str) -> WorkerReply {
    Log::info(&format!("request rejected: {why}"));
    WorkerReply {
        header: WorkerResponse::err(id, error),
        payload: Vec::new(),
        shutdown: false,
    }
}

fn skip_ws(b: &[u8], p: &mut usize) {
    while *p < b.len() && matches!(b[*p], b' ' | b'\t' | b'\r' | b'\n') {
        *p += 1;
    }
}

fn read_json_string(b: &[u8], p: &mut usize) -> Option<String> {
    if b.get(*p) != Some(&b'"') {
        return None;
    }
    *p += 1;
    let start = *p;
    let mut has_escape = false;
    while *p < b.len() {
        match b[*p] {
            b'\\' => {
                has_escape = true;
                *p += 1;
                if *p >= b.len() {
                    return None;
                }
                *p += 1;
            }
            b'"' => {
                let slice = &b[start..*p];
                *p += 1;
                if !has_escape {
                    return std::str::from_utf8(slice).ok().map(str::to_string);
                }
                return serde_json::from_slice::<String>(&b[start - 1..*p]).ok();
            }
            _ => *p += 1,
        }
    }
    None
}

fn read_json_i64(b: &[u8], p: &mut usize) -> Option<i64> {
    let start = *p;
    if b.get(*p) == Some(&b'-') {
        *p += 1;
    }
    let digit_start = *p;
    while *p < b.len() && b[*p].is_ascii_digit() {
        *p += 1;
    }
    if *p == digit_start {
        return None;
    }
    if *p < b.len() && matches!(b[*p], b'.' | b'e' | b'E') {
        return None;
    }
    std::str::from_utf8(&b[start..*p]).ok()?.parse::<i64>().ok()
}

fn skip_json_value(b: &[u8], p: &mut usize) -> bool {
    skip_ws(b, p);
    if *p >= b.len() {
        return false;
    }
    match b[*p] {
        b'"' => read_json_string(b, p).is_some(),
        b'{' | b'[' => {
            let mut depth = 0usize;
            while *p < b.len() {
                match b[*p] {
                    b'"' => {
                        if read_json_string(b, p).is_none() {
                            return false;
                        }
                    }
                    b'{' | b'[' => {
                        depth += 1;
                        *p += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        *p += 1;
                        if depth == 0 {
                            return true;
                        }
                    }
                    _ => *p += 1,
                }
            }
            false
        }
        _ => {
            let start = *p;
            while *p < b.len()
                && !matches!(
                    b[*p],
                    b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n'
                )
            {
                *p += 1;
            }
            *p > start
        }
    }
}
