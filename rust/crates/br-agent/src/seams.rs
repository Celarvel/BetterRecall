// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Subsystem trait surfaces for `CaptureService`, `KeyframePipeline`, and `ImageDecoder`.
//! Replay and audio seams from A4/A5 were replaced by real implementations in stage A6.

use br_contracts::ReplayTextStatus;

use crate::native::Rect;

/// Trait surface for `CaptureService`.
pub trait CaptureSubsystem: Send + Sync {
    fn start(&self);
    fn apply_settings(&self);
    fn rebuild(&self);
    fn request_rebuild(&self, why: &'static str);
    fn retry_all(&self);
    fn on_foreground_changed(&self);
    fn forget_recent(&self);
    fn panic(&self);
    fn monitor_bounds(&self) -> Vec<(i32, Rect)>;
    fn replay_text(&self) -> Option<ReplayTextStatus>;
    fn replay_text_behind_secs(&self) -> i64;
    fn replay_active(&self) -> bool;
    fn replay_last_error(&self) -> Option<String>;
    /// 0.4.6 C3: true while any output actively captures via WGC.
    fn any_wgc_active(&self) -> bool {
        false
    }
    /// 0.4.6 C3.B5: `capture-border-off:*` or `capture-border-policy` when WGC is wanted but blocked.
    fn wgc_blocked_warning(&self) -> Option<&'static str> {
        None
    }
    /// 0.4.6 C3.B5: WGC border state label (`Some` only when any output wants or uses WGC).
    fn wgc_border_status(&self) -> Option<&'static str> {
        None
    }
    /// 0.4.6 C3.B2: re-evaluates screenshot border consent and returns the new state label.
    fn recheck_borderless(&self) -> String {
        "unknown".to_string()
    }
    fn diagnostics(&self) -> Option<String>;
    fn stop(&self);
}

/// 0.4.6 P6: per-reason counters exposed by [`KeyframeSubsystem::drop_counts`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyframeDropCounts {
    pub unchecked: i64,
    pub ocr_timeouts: i64,
    pub worker_busy: i64,
    pub superseded: i64,
    pub held_total: i64,
    pub hold_recovered: i64,
}

/// Trait surface for `KeyframePipeline`.
pub trait KeyframeSubsystem: Send + Sync {
    fn mark_all_unchecked(&self);
    fn clear_hold(&self, why: &str);
    fn ocr_not_installed(&self) -> bool;
    fn drop_counts(&self) -> KeyframeDropCounts;
    fn ocr_failing(&self) -> bool;
    fn entities_missing(&self) -> bool;
    fn budget_status(&self) -> Option<String>;
    fn diagnostics(&self) -> Option<String>;
    fn stop(&self);
}

/// Formats the worker can decode directly (`ImageCodec.CommonlyDecodable`).
pub fn commonly_decodable(mime: &str) -> bool {
    matches!(mime, "image/webp" | "image/jpeg" | "image/png")
}

/// Trait surface for `ImageCodec::decode_bgra` (consumed by `EmbeddingScheduler`).
pub trait ImageDecoder: Send + Sync {
    fn decode_bgra(&self, bytes: &[u8], mime: &str) -> Result<(Vec<u8>, i32, i32), String>;
}

/// Fallback decoder for unit tests that do not exercise AVIF/JXL decoding.
pub struct UnavailableImageDecoder;

impl ImageDecoder for UnavailableImageDecoder {
    fn decode_bgra(&self, _bytes: &[u8], mime: &str) -> Result<(Vec<u8>, i32, i32), String> {
        Err(format!("Image codec not available for {mime}."))
    }
}
