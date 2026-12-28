// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate screenshots out (plan 0.7.0 s18): image handles, request and destination types, cancel epoch, reply box and multipart bodies.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use zeroize::Zeroize;

pub const MAX_SHOT_BYTES: usize = 12 * 1024 * 1024;
pub const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_MAX_PX: u32 = 1920;
pub const MIN_MAX_PX: u32 = 64;
pub const MAX_MAX_PX: u32 = 7680;
pub const CONFIRM_TIMEOUT_MS: u64 = 60_000;
pub const REPLY_WAIT_MS: u64 = CONFIRM_TIMEOUT_MS + 30_000;

pub const ERR_SHOTS_OFF: &str = "Screenshots out is off (Settings > Recall Gate > Let rules send screenshots).";
pub const ERR_SHOT_BLOCKED: &str = "Screenshot blocked: it was not confirmed.";
pub const ERR_SHOT_CANCELLED: &str = "Screenshot cancelled: BetterRecall was locked or Recall Gate stopped.";
pub const ERR_SHOT_LOCKED: &str = "BetterRecall is currently locked.";
pub const ERR_SHOT_RATE: &str = "Too many images sent in the last minute (12 MB limit shared with MCP).";
pub const ERR_SHOT_TOO_BIG: &str = "Screenshot is larger than 12 MB; set a smaller max_px or use jpg.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotSource {
    Now,
    Capture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotFormat {
    Png,
    Jpg,
}

impl ShotFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpg),
            _ => None,
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpg => "image/jpeg",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShotRequest {
    pub source: ShotSource,
    pub app: Option<String>,
    pub monitor: Option<u32>,
    pub id: Option<String>,
    pub format: ShotFormat,
    pub max_px: u32,
}

pub struct ShotImage {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub width: i32,
    pub height: i32,
    pub epoch: u64,
    pub redaction: br_contracts::mcp_prompt::RedactionLevel,
    pub shipped: bool,
}

impl ShotImage {
    pub fn new(bytes: Vec<u8>, format: ShotFormat, width: i32, height: i32) -> Self {
        Self {
            bytes,
            mime: format.mime(),
            width,
            height,
            epoch: epoch(),
            redaction: Default::default(),
            shipped: false,
        }
    }

    pub fn shipped_png(bytes: Vec<u8>) -> Option<Self> {
        let size = |at: usize| bytes.get(at..at + 4).map(|b| i32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        let (width, height) = (size(16)?, size(20)?);
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || width <= 0 || height <= 0 {
            return None;
        }
        let mut img = Self::new(bytes, ShotFormat::Png, width, height);
        img.shipped = true;
        Some(img)
    }

    pub fn meta_json(&self) -> Value {
        json!({
            "image": true,
            "mime": self.mime,
            "width": self.width,
            "height": self.height,
            "bytes": self.bytes.len(),
        })
    }

    pub fn ext(&self) -> &'static str {
        if self.mime == "image/png" { "png" } else { "jpg" }
    }
}

impl Drop for ShotImage {
    fn drop(&mut self) {
        // PRIVACY: Zeroize screenshot bytes as soon as the last handle to them is dropped.
        self.bytes.zeroize();
    }
}

#[derive(Debug, Clone)]
pub enum ShotDest {
    Http { host: String },
    File { path: String },
    Pipe { name: String },
    Caller { display: String },
}

impl ShotDest {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Http { .. } => "http",
            Self::File { .. } => "file",
            Self::Pipe { .. } => "pipe",
            Self::Caller { .. } => "reply",
        }
    }

    pub fn target(&self) -> &str {
        match self {
            Self::Http { host } => host,
            Self::File { path } => path,
            Self::Pipe { name } => name,
            Self::Caller { display } => display,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Http { host } => format!("Web address on host {host}"),
            Self::File { path } => format!("File {path}"),
            Self::Pipe { name } => format!("Program listening on pipe {name}"),
            Self::Caller { display } => format!("The program that ran the rule: {display}"),
        }
    }
}

static EPOCH: AtomicU64 = AtomicU64::new(1);
static LOCKED: AtomicBool = AtomicBool::new(true);

pub fn epoch() -> u64 {
    EPOCH.load(Ordering::Acquire)
}

// LOCK: lock, panic, purge and Recall Gate stopping bump the epoch so every screenshot taken before is never sent.
pub fn cancel_all() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
}

pub fn set_locked(locked: bool) {
    if locked && !LOCKED.swap(true, Ordering::AcqRel) {
        cancel_all();
    } else if !locked {
        LOCKED.store(false, Ordering::Release);
    }
}

pub fn locked() -> bool {
    LOCKED.load(Ordering::Acquire)
}

pub fn still_valid(img: &ShotImage) -> bool {
    img.shipped || (img.epoch == epoch() && !locked())
}

pub enum ReplyOutcome {
    Image(Arc<ShotImage>),
    Done,
    Cancelled,
}

enum ReplySlot {
    Pending,
    Image(Arc<ShotImage>),
    Cancelled,
}

#[derive(Default)]
pub struct ReplyBox {
    slots: Mutex<HashMap<u64, ReplySlot>>,
    cv: Condvar,
}

impl ReplyBox {
    pub fn register(&self, run_id: u64) {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_id, ReplySlot::Pending);
    }

    pub fn put(&self, run_id: u64, img: Arc<ShotImage>) -> Result<(), String> {
        let mut g = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        match g.get(&run_id) {
            Some(ReplySlot::Pending) => {
                g.insert(run_id, ReplySlot::Image(img));
                self.cv.notify_all();
                Ok(())
            }
            Some(ReplySlot::Image(_)) => Err("reply was already sent for this run".to_string()),
            _ => Err("reply needs a caller: start the rule with gate run from another program".to_string()),
        }
    }

    pub fn finish(&self, run_id: u64) {
        let mut g = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(g.get(&run_id), Some(ReplySlot::Pending)) {
            g.remove(&run_id);
            self.cv.notify_all();
        }
    }

    pub fn cancel(&self, run_id: u64) {
        let mut g = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(g.get(&run_id), Some(ReplySlot::Pending)) {
            g.insert(run_id, ReplySlot::Cancelled);
            self.cv.notify_all();
        }
    }

    pub fn wait(&self, run_id: u64, timeout: Duration) -> ReplyOutcome {
        let deadline = Instant::now() + timeout;
        let mut g = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match g.get(&run_id) {
                Some(ReplySlot::Pending) => {}
                None => return ReplyOutcome::Done,
                Some(ReplySlot::Cancelled) => {
                    g.remove(&run_id);
                    return ReplyOutcome::Cancelled;
                }
                Some(ReplySlot::Image(_)) => {
                    return match g.remove(&run_id) {
                        Some(ReplySlot::Image(img)) if still_valid(&img) => ReplyOutcome::Image(img),
                        _ => ReplyOutcome::Cancelled,
                    };
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                g.remove(&run_id);
                return ReplyOutcome::Done;
            }
            g = self
                .cv
                .wait_timeout(g, left.min(Duration::from_millis(500)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub fn clear(&self) {
        let mut g = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        for v in g.values_mut() {
            *v = ReplySlot::Cancelled;
        }
        self.cv.notify_all();
    }
}

pub fn multipart_body(field: &str, img: &ShotImage) -> (String, Vec<u8>) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let boundary = loop {
        let b = format!("BetterRecallGate{nanos:016x}{seq:08x}");
        if !img.bytes.windows(b.len()).any(|w| w == b.as_bytes()) {
            break b;
        }
        seq = SEQ.fetch_add(1, Ordering::Relaxed);
    };
    let mut body = Vec::with_capacity(img.bytes.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"screenshot.{}\"\r\nContent-Type: {}\r\n\r\n",
            img.ext(),
            img.mime
        )
        .as_bytes(),
    );
    body.extend_from_slice(&img.bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

pub fn multipart_field_ok(field: &str) -> bool {
    !field.is_empty()
        && field.len() <= 64
        && field.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}
