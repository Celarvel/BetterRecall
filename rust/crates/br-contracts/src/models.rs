// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use chrono::{DateTime, Duration, Utc};
use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::json::{dotnet_base64, dotnet_float, utc_timestamp};

// ---- UI, public IPC, and Core domain models (src/BetterRecall.Contracts/Models.cs) ----

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureKind {
    #[default]
    Screen,
    Audio,
    Replay,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    #[default]
    Hybrid,
    Text,
    Vector,
}

/// Row metadata. Never carries text or pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureMeta {
    pub id: String,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub monitor: i32,
    pub duration_ms: i32,
    pub has_thumb: bool,
    pub embedded: bool,
    #[serde(default)]
    pub site: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_offset_ms: Option<i32>,
}

/// Screen capture handed from the agent to the store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewScreenCapture {
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub app: String,
    pub exe_path: String,
    pub title: String,
    pub monitor: i32,
    pub width: i32,
    pub height: i32,
    #[serde(rename = "dHash")]
    pub d_hash: u64,
    #[serde(with = "dotnet_base64")]
    pub image: Vec<u8>,
    pub image_mime: String,
    pub keep_keyframe: bool,
    #[serde(default)]
    pub site: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub change: Option<f64>,
    #[serde(default)]
    pub switch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_rev: Option<String>,
}

/// Store files on disk and the free pages inside them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageUse {
    pub file_bytes: i64,
    pub free_bytes: i64,
}

impl StorageUse {
    pub fn live_bytes(&self) -> i64 {
        (self.file_bytes - self.free_bytes).max(0)
    }
}

/// `export`: time window and optional app, written as a zip of decrypted images plus `captures.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    #[serde(with = "utc_timestamp")]
    pub from: DateTime<Utc>,
    #[serde(with = "utc_timestamp")]
    pub to: DateTime<Utc>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default)]
    pub jpeg: bool,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub count: i32,
    pub images: i32,
    pub bytes: i64,
}

/// Frame sampled from a saved replay, handed from the agent to the store (kind replay).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewReplayFrame {
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub replay_id: String,
    pub offset_ms: i32,
    pub app: String,
    pub title: String,
    pub monitor: i32,
    pub width: i32,
    pub height: i32,
    #[serde(with = "dotnet_base64")]
    pub image: Vec<u8>,
    pub image_mime: String,
    #[serde(default)]
    pub site: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub captured_at: Option<DateTime<Utc>>,
}

/// Speech segment after transcription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewAudioCapture {
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub source: String,
    pub duration_ms: i32,
    pub text: String,
    pub language: String,
    /// 0.4.6 A7: system audio: the app that made the sound (falls back to the foreground app);
    /// microphone: the foreground app.
    pub app: String,
    /// 0.4.6 A7: the app in front while it was heard (empty from agents before 0.4.6).
    #[serde(default)]
    pub fg_app: String,
}

/// Work the scheduler hands to the worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingJob {
    pub id: String,
    pub kind: CaptureKind,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "dotnet_base64::opt"
    )]
    pub image: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// 0.4.6 P0: a new capture not yet visible (store state 0), not a backlog job (stale
    /// vector, audio item, re-OCR). The scheduler pulls these ahead of queued backlog jobs.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingInfo {
    pub model_id: String,
    pub revision: String,
    pub dim: i32,
    /// Optional identity of the text tower (manifest `textRevision`): when equal to the previous
    /// space's text identity, existing text vectors stay valid and only image vectors re-embed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_revision: Option<String>,
    /// True when the active embedder is text-only (Lite) or embeds screens by text rather than
    /// images: with a matching `text_revision`, no vectors need re-embedding.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text_only: bool,
}

impl EmbeddingInfo {
    /// Identity of the text tower: `text_revision` when set and non-empty, else `revision`.
    pub fn text_identity(&self) -> &str {
        self.text_revision
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.revision)
    }

    /// True when `self` declares a `text_revision` that matches `old`'s text tower identity.
    pub fn shares_text_tower(&self, old: &Self) -> bool {
        self.text_revision
            .as_deref()
            .filter(|s| !s.is_empty())
            .is_some_and(|tr| tr == old.text_identity())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    pub q: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub from: Option<DateTime<Utc>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub to: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Vec<CaptureKind>>,
    #[serde(default)]
    pub mode: SearchMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub id: String,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    #[serde(serialize_with = "dotnet_float::ser_f32")]
    pub score: f32,
    pub snippet: String,
    pub has_thumb: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<i32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f32"
    )]
    pub cosine: Option<f32>,
    #[serde(default)]
    pub text_match: bool,
    #[serde(default)]
    pub weak: bool,
    #[serde(default)]
    pub site: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_offset_ms: Option<i32>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_i64(n: &i64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub count: i32,
    pub truncated: bool,
    pub took_ms: i64,
    pub results: Vec<SearchHit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_more: bool,
}

/// Result of `get`: hit plus full stored text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDetail {
    pub id: String,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub text: String,
    pub has_thumb: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<i32>,
    #[serde(default)]
    pub site: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_offset_ms: Option<i32>,
    /// 0.4.6 A7: audio rows: the app in front while the sound was heard (empty when it is the
    /// same as `app` or unknown).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fg_app: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureInfo {
    pub id: String,
    #[serde(default)]
    pub exe: String,
    #[serde(default)]
    pub monitor: i32,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_pct: Option<f64>,
    #[serde(default)]
    pub is_switch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_rev: Option<String>,
    #[serde(default)]
    pub image_mime: String,
    #[serde(default)]
    pub image_bytes: i64,
}

/// Bytes serialise as the JSON field `"base64"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThumbData {
    pub id: String,
    pub mime: String,
    pub width: i32,
    pub height: i32,
    #[serde(rename = "base64", with = "dotnet_base64")]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreStats {
    pub rows: i64,
    pub bytes: i64,
    pub thumb_bytes: i64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub oldest: Option<DateTime<Utc>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub newest: Option<DateTime<Utc>>,
    pub pending_embeddings: i32,
    /// 0.4.6 P0: captures saved but not indexed yet (state 0 with a job); `pending_embeddings`
    /// counts every job, the backlog included.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub pending_new: i64,
    pub vectors: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioState {
    pub system: bool,
    pub mic: bool,
    /// 0.4.6 A5 (F8): system audio is on in settings but Windows has no active output device.
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_output_device: bool,
    /// 0.4.6 A5 (F8): the microphone is on in settings but Windows has no recording device.
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_mic_device: bool,
    /// 0.4.6 A3: an open source dropped at least 20 % of its speech in the last 10 minutes
    /// (off again below 10 %).
    #[serde(default, skip_serializing_if = "is_false")]
    pub dropping: bool,
    /// 0.4.6 A4 (F7): the speech detector or Whisper is not installed; sent whether or not audio
    /// is on, so the UI can grey the switches.
    #[serde(default, skip_serializing_if = "is_false")]
    pub models_missing: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueState {
    pub pending: i32,
}

/// 0.4.5: background re-OCR and re-embedding of older captures after a model update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexStatus {
    pub offer_ocr: i64,
    pub offer_embed: i64,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub total: i64,
    pub done: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// 0.4.6 P9: why replay text masks are currently unchecked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReplayTextReason {
    /// Reads fail (5 in a row) or none succeeded in the last minute.
    Failing,
    /// The OCR worker is starting or loading its model.
    Starting,
    /// Reads work, but this screen waits behind other worker jobs.
    Behind,
}

/// 0.4.6 P9: reasoned state for the replay-text banner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayTextStatus {
    pub reason: ReplayTextReason,
    /// Longest time a screen has been unchecked, seconds.
    pub unchecked_secs: i64,
    /// Screens unchecked (count, no names).
    pub screens: i32,
}

/// 0.4.6 C3.B2: reply to `capture recheck`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRecheck {
    pub borderless: String,
}

/// 0.4.6 P6: per-reason capture drop counts since agent start (capped to 24 h).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDrops {
    /// Keyframes not saved because their text could not be checked (fail-closed).
    pub unchecked: i64,
    pub ocr_timeouts: i64,
    pub nsfw: i64,
    /// Grabs lost because the pipeline could not take them (queue full or closed).
    pub worker_busy: i64,
    pub superseded: i64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub guard: BTreeMap<String, i64>,
    #[serde(with = "utc_timestamp")]
    pub since: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexQueueStatus {
    pub waiting_new: i64,
    pub backlog: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs_per_min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_secs: Option<i64>,
    pub long: bool,
}

pub const INDEX_QUEUE_LONG_SECS: i64 = 600;
pub const INDEX_QUEUE_CLEAR_SECS: i64 = 300;
pub const INDEX_QUEUE_LONG_COUNT: i64 = 500;

pub fn index_queue_long(waiting_new: i64, wait_secs: Option<i64>, was_long: bool) -> bool {
    if wait_secs.is_some_and(|s| s > INDEX_QUEUE_LONG_SECS) || waiting_new > INDEX_QUEUE_LONG_COUNT {
        return true;
    }
    if !was_long {
        return false;
    }
    let time_clear = wait_secs.is_none_or(|s| s < INDEX_QUEUE_CLEAR_SECS);
    !(time_clear && waiting_new < INDEX_QUEUE_LONG_COUNT / 2)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatus {
    pub capturing: bool,
    pub paused: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub paused_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    pub locked: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub unlocked_until: Option<DateTime<Utc>>,
    pub audio: AudioState,
    pub queue: QueueState,
    pub device: String,
    pub store: StoreStats,
    pub retention_days: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkeys_failed: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
    #[serde(default)]
    pub user_paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlock_needs: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_detail: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub wrong_account: bool,
    /// True while `<home>\developer-mode-used` exists (Developer Mode was used on this PC).
    #[serde(default, skip_serializing_if = "is_false")]
    pub developer_mode_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reindex: Option<ReindexStatus>,
    /// 0.4.5: BetterRecall is giving the GPU to these programs (`governance.gpuYield`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_yield: Option<crate::gpu_yield::GpuYieldStatus>,
    /// 0.4.6 P1: OCR is enabled, and the worker reported that the OCR model is not installed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ocr_not_installed: bool,
    /// 0.4.6 P6: capture drop counts since `since` (present only when any count > 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_drops: Option<CaptureDrops>,
    /// 0.4.6 P9: reasoned state for the replay-text banner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_text: Option<ReplayTextStatus>,
    /// 0.4.6 C3.B5: WGC screenshot-border state when an output wants or uses WGC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wgc_border: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_queue: Option<IndexQueueStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_engine: Option<NsfwEngineStatus>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NsfwEngineStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<bool>,
}

impl NsfwEngineStatus {
    pub fn from_hello(h: &WorkerHello) -> Option<Self> {
        let s = Self {
            level: h.nsfw_level.clone(),
            precision: h.nsfw_precision.clone(),
            device: h.nsfw_device.clone(),
            head: h.nsfw_head,
        };
        (s != Self::default()).then_some(s)
    }
}

/// Stream event (`subscribe` and `subscribe captures`): captures left the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovedEvent {
    pub event: String,
    pub reason: String,
    pub ids: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub from: Option<DateTime<Utc>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub to: Option<DateTime<Utc>>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub pipe: String,
    pub client_pid: i32,
    pub client_image: String,
    pub verb: String,
    pub result_count: i32,
    pub query_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeResult {
    pub purged: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undeleted: Option<i32>,
}

/// `{"items":[...]}` replies (`timeline`, `audit`, `replay list`, `history`, `chat list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemsReply<T> {
    pub items: Vec<T>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FacetCount {
    pub name: String,
    pub count: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FacetsReply {
    pub apps: Vec<FacetCount>,
    pub sites: Vec<FacetCount>,
}

/// A stretch when an MCP client paused capture: the timeline shows it as a marked gap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PauseSpan {
    #[serde(with = "utc_timestamp")]
    pub from: DateTime<Utc>,
    #[serde(with = "utc_timestamp")]
    pub to: DateTime<Utc>,
    pub by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub q: String,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockReply {
    pub unlocked: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeConfirmReply {
    pub confirm: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionReply {
    pub app: String,
    pub protocol: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayClip {
    pub id: String,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub duration_ms: i32,
    pub bytes: i64,
    pub encrypted: bool,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordStatus {
    pub set: bool,
    pub hello_available: bool,
    pub retry_after_s: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryStatus {
    pub set: bool,
    pub retry_after_s: i32,
}

/// `os-integrity` UI verb reply: last OS Integrity report with ignore state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OsIntegrityState {
    /// `security.osIntegrity`.
    pub enabled: bool,
    /// A check is running now.
    pub running: bool,
    /// UTC start of the last run (`YYYY-MM-DDTHH:MM:SSZ`), absent before the first run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<String>,
    pub elapsed_ms: u64,
    /// One row per check, in table order.
    pub rows: Vec<OsIntegrityRow>,
    /// Open (not ignored) findings by severity.
    pub critical_open: u32,
    pub warning_open: u32,
    pub info_open: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OsIntegrityRow {
    /// Check id, e.g. `winlogon`.
    pub check: String,
    pub title: String,
    /// `critical` | `warning` | `info` (the check's own severity).
    pub severity: String,
    /// `clean` | `findings` | `notChecked` | `notPresent`.
    pub state: String,
    /// Why the check did not run (`notChecked`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub findings: Vec<OsIntegrityFinding>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OsIntegrityFinding {
    pub severity: String,
    pub title: String,
    pub detail: String,
    /// Value fingerprint used by `os-integrity ignore`.
    pub fingerprint: String,
    /// What the user can do themselves; BetterRecall only checks, it never changes Windows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual: Option<String>,
    pub ignored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryCodeReply {
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiUsage {
    pub day: String,
    pub requests: i32,
    pub tokens: i64,
    pub request_limit: i32,
    pub token_limit: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiStatus {
    pub enabled: bool,
    pub key_set: bool,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AiUsage>,
    #[serde(default)]
    pub local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSource {
    pub id: String,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub site: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_offset_ms: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatApprovalItem {
    pub id: String,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub site: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_mime: Option<String>,
    #[serde(
        rename = "base64",
        default,
        skip_serializing_if = "Option::is_none",
        with = "dotnet_base64::opt"
    )]
    pub image: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<ChatSource>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<ChatApprovalItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub retry_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AiUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
    #[serde(with = "utc_timestamp")]
    pub created: DateTime<Utc>,
    #[serde(with = "utc_timestamp")]
    pub updated: DateTime<Utc>,
    pub messages: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub seq: i32,
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub role: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<ChatSource>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatDetail {
    pub chat: ChatSummary,
    pub messages: Vec<ChatMessage>,
    pub approved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRecord {
    pub id: String,
    pub title: String,
    #[serde(with = "utc_timestamp")]
    pub created: DateTime<Utc>,
    #[serde(with = "utc_timestamp")]
    pub updated: DateTime<Utc>,
    pub provider: String,
    pub model: String,
    pub transcript: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescribePreview {
    pub token: String,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub mime: String,
    pub width: i32,
    pub height: i32,
    pub redacted: bool,
    #[serde(rename = "base64", with = "dotnet_base64")]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescribeResult {
    pub text: String,
    pub provider: String,
    pub model: String,
    pub took_ms: i64,
}

// ---- Full benchmark and recommendations ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuInfo {
    pub name: String,
    pub vendor: String,
    pub integrated: bool,
    pub vram_mb: i64,
    pub luid: String,
    pub driver: String,
    pub codecs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NpuInfo {
    pub name: String,
    pub driver: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorInfo {
    pub index: i32,
    pub width: i32,
    pub height: i32,
    pub refresh_hz: i32,
    pub adapter: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareInfo {
    pub cpu: String,
    pub cores: i32,
    pub threads: i32,
    pub ram_mb: i64,
    pub has_battery: bool,
    pub gpus: Vec<GpuInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npu: Option<NpuInfo>,
    pub monitors: Vec<MonitorInfo>,
    pub os: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncoderBench {
    pub adapter: String,
    pub codec: String,
    pub api: String,
    pub layout: String,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub ok: bool,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub encode_ms_p95: f64,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub cpu_percent: f64,
    pub working_set_mb: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureBench {
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub tick_ms: f64,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub keyframe_encode_ms: f64,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub cross_adapter_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyframe_encoder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchBench {
    pub rows: i64,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub vector_ms: f64,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub hybrid_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recommendation {
    pub key: String,
    pub value: String,
    pub current: String,
    pub reason: String,
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub needs_confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchReport {
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub took_ms: i64,
    pub hardware: HardwareInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference: Option<BenchResult>,
    pub encoders: Vec<EncoderBench>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<CaptureBench>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchBench>,
    pub recommendations: Vec<Recommendation>,
    /// 0.4.5: CPU thread counts timed on a CPU without efficiency cores, and Auto's pick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_threads: Option<crate::cpu_threads::CpuThreadsBench>,
}

// ---- MCP tool list message types (matching BetterRecall.Mcp.McpServer ToolsJson) ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolList {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_type: Option<String>,
    pub tools: Vec<McpTool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTool {
    pub name: String,
    pub title: String,
    pub description: String,
    pub input_schema: McpInputSchema,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<McpOutputSchema>,
    pub annotations: McpToolAnnotations,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOutputSchema {
    #[serde(rename = "type")]
    pub schema_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<McpOutputProperties>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
}

/// Order-preserving JSON object for MCP `outputSchema.properties`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpOutputProperties(pub Vec<(String, McpOutputProperty)>);

impl Serialize for McpOutputProperties {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for McpOutputProperties {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PropsVisitor;
        impl<'de> Visitor<'de> for PropsVisitor {
            type Value = McpOutputProperties;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object of MCP output schema properties")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, McpOutputProperty>()? {
                    entries.push((k, v));
                }
                Ok(McpOutputProperties(entries))
            }
        }
        deserializer.deserialize_map(PropsVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOutputProperty {
    #[serde(rename = "type")]
    pub prop_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<McpSchemaItems>,
    #[serde(rename = "enum", default, skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpInputSchema {
    #[serde(rename = "type")]
    pub schema_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<McpSchemaProperties>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
    pub additional_properties: bool,
}

/// Order-preserving JSON object for MCP `inputSchema.properties`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpSchemaProperties(pub Vec<(String, McpSchemaProperty)>);

impl Serialize for McpSchemaProperties {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for McpSchemaProperties {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PropsVisitor;
        impl<'de> Visitor<'de> for PropsVisitor {
            type Value = McpSchemaProperties;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object of MCP schema properties")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, McpSchemaProperty>()? {
                    entries.push((k, v));
                }
                Ok(McpSchemaProperties(entries))
            }
        }
        deserializer.deserialize_map(PropsVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSchemaProperty {
    #[serde(rename = "type")]
    pub prop_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<McpSchemaItems>,
    #[serde(rename = "enum", default, skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<String>>,
    /// Optional: several 0.4.x tool properties carry no description (sweep 12 purge port).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_length: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_length: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSchemaItems {
    #[serde(rename = "type")]
    pub item_type: String,
    #[serde(rename = "enum", default, skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolAnnotations {
    pub read_only_hint: bool,
    pub open_world_hint: bool,
}

// ---- Interfaces.cs shared value types ----

#[derive(Debug, Error)]
#[error("Capture at {} is inside a purged window.", utc_timestamp::format_utc(.0))]
pub struct PurgedWindowError(pub DateTime<Utc>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeScope {
    pub kind: String,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub app: Option<String>,
    pub site: Option<String>,
    pub id: Option<String>,
}

impl PurgeScope {
    pub fn for_site(site: impl Into<String>) -> Self {
        Self {
            kind: "site".to_string(),
            from: None,
            to: None,
            app: None,
            site: Some(site.into()),
            id: None,
        }
    }

    pub fn for_id(id: impl Into<String>) -> Self {
        Self {
            kind: "id".to_string(),
            from: None,
            to: None,
            app: None,
            site: None,
            id: Some(id.into()),
        }
    }

    pub fn last(span: Duration) -> Self {
        let now = Utc::now();
        Self {
            kind: "last".to_string(),
            from: Some(now - span),
            to: Some(now),
            app: None,
            site: None,
            id: None,
        }
    }

    pub fn range(from: DateTime<Utc>, to: DateTime<Utc>) -> Self {
        Self {
            kind: "range".to_string(),
            from: Some(from),
            to: Some(to),
            app: None,
            site: None,
            id: None,
        }
    }

    pub fn for_app(app: impl Into<String>) -> Self {
        Self {
            kind: "app".to_string(),
            from: None,
            to: None,
            app: Some(app.into()),
            site: None,
            id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeNotice {
    pub reason: String,
    pub ids: Vec<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub newest: Option<DateTime<Utc>>,
    pub scope: Option<String>,
}

impl PurgeNotice {
    pub fn by_user(&self) -> bool {
        self.reason == "purge" || self.reason == "all"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreHostOptions {
    pub home: PathBuf,
    pub install_dir: PathBuf,
}

// ---- worker protocol payloads (docs/v1-design.md section 4) ----

/// Worker hello reply payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerHello {
    pub protocol: i32,
    pub device: String,
    pub ep: String,
    pub model: String,
    pub revision: String,
    pub dim: i32,
    pub asr: bool,
    pub vad: bool,
    pub missing: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_device: Option<String>,
    /// 0.4.4: `false` when `inference.laptopMode` keeps image embedding off this PC
    /// (`npuElseWindowsOcr` without an NPU): the agent embeds screens by their OCR text. Absent
    /// otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_embedding: Option<bool>,
    /// 0.4.5: stable id of the primary OCR text recogniser (`"<rec file>@<12-hex sha256>"`).
    /// Absent when OCR models are missing or ONNX OCR is not active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_model: Option<String>,
    /// Optional text-tower identity (`manifest.textRevision`) when only the vision tower changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_revision: Option<String>,
    /// 0.4.6 X1e: effective NSFW filter level (`fast` | `balanced` | `strongest`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_level: Option<String>,
    /// 0.4.6 X1e: loaded CNN precision (`fp32` | `fp16` | `int8`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_precision: Option<String>,
    /// 0.4.6 X3a: active embedding model family (`betterrecall` | `siglip2` | `text`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_head: Option<bool>,
}

/// 0.4.6 X3a: work estimate returned by `embedding_switch_estimate(family)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingSwitchEstimate {
    pub captures: i64,
    pub eta_s: i64,
}

/// Entity found by the NER model in an OCR line: UTF-16 Start and Length in the line text.
/// Label: person | address | location.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrEntity {
    pub start: i32,
    pub length: i32,
    pub label: String,
    #[serde(serialize_with = "dotnet_float::ser_f32")]
    pub score: f32,
}

/// One recognised text line in keyframe pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrLine {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(serialize_with = "dotnet_float::ser_f32")]
    pub confidence: f32,
    pub cuts: Vec<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entities: Option<Vec<OcrEntity>>,
}

/// OCR reply: lines top to bottom, the engine that read them ("onnx" | "windows") and the time taken.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrResult {
    pub lines: Vec<OcrLine>,
    pub engine: String,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub ms: f64,
    #[serde(default)]
    pub entities_missing: bool,
}

/// One timestamped segment in a speech transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSegment {
    pub start_ms: i32,
    pub end_ms: i32,
    pub text: String,
}

/// Speech transcription result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscribeResult {
    pub speech: bool,
    pub text: String,
    pub language: String,
    pub segments: Vec<TranscriptSegment>,
    pub ms: i64,
    /// 0.4.6 A2: speech the VAD found in the clip, in ms (0 from workers before 0.4.6).
    #[serde(default)]
    pub speech_ms: i64,
}

/// One device benchmark row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchDevice {
    pub device: String,
    pub ep: String,
    pub ok: bool,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub image_ms: f64,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub text_ms: f64,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub cosine: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_device: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub compile_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    #[serde(default)]
    pub adapter_auto: bool,
}

/// Per device and image-token budget, measured by the worker bench.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenBench {
    pub device: String,
    pub image_tokens: i32,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub image_ms: f64,
}

/// One NSFW filter benchmark row (device x precision).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NsfwBenchRow {
    pub device: String,
    pub ep: String,
    pub precision: String,
    pub ok: bool,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub ms: f64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub diff: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub chosen: bool,
}

/// Result of the `bench` worker op.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchResult {
    pub chosen: String,
    pub devices: Vec<BenchDevice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Vec<TokenBench>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw: Option<Vec<NsfwBenchRow>>,
}

/// Request header for the worker pipe. Unused fields stay None.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerRequest {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stride: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub nsfw: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entities: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_boxes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_explore: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recogniser_unload_s: Option<u64>,
}

/// 0.4.6 X1e: scores from the Celarvel NSFW Filter CNN and Embedding 1.1 head.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NsfwScores {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub head_yes: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub head_border: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub filter_nsfw: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub filter_border: Option<f64>,
}

/// Response header for the worker pipe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerResponse {
    pub id: i64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim: Option<i32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hello: Option<WorkerHello>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<TranscribeResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bench: Option<BenchResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr: Option<OcrResult>,
    // embed_image, embed_text, bench (sweep 4 A-M3): the embedder that served the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// `benchThreads` (0.4.5): `None` on a hybrid CPU or when nothing could be timed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_threads: Option<crate::cpu_threads::CpuThreadsBench>,
    /// 0.4.6 P5: set only on an NSFW drop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_scores: Option<NsfwScores>,
}

impl WorkerResponse {
    /// Constructs a successful response header with optional fields cleared.
    pub fn ok(id: i64) -> Self {
        Self {
            id,
            ok: true,
            error: None,
            dim: None,
            ms: None,
            dropped: None,
            hello: None,
            transcript: None,
            bench: None,
            ocr: None,
            model: None,
            revision: None,
            device: None,
            cpu_threads: None,
            nsfw_scores: None,
        }
    }

    /// Constructs a failure response header with an error string.
    pub fn err(id: i64, error: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            error: Some(error.into()),
            dim: None,
            ms: None,
            dropped: None,
            hello: None,
            transcript: None,
            bench: None,
            ocr: None,
            model: None,
            revision: None,
            device: None,
            cpu_threads: None,
            nsfw_scores: None,
        }
    }
}

/// Reply to the UI-pipe `ocr retry` verb (0.4.3): text recognition is tried again at once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrRetry {
    /// True when the failure state was cleared and the next keyframe tests text recognition again.
    pub retried: bool,
    /// Model components text recognition needs that are not installed (`ocr`, `ner`). A missing
    /// `ocr` means a retry cannot help: the warning stays until the model is downloaded.
    #[serde(default)]
    pub models_missing: Vec<String>,
}

// ---- models page (R7, stage I4) ----

/// One model component entry returned by the UI-pipe `models list` verb.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelComponent {
    pub id: String,
    pub title: String,
    pub description: String,
    pub sets: Vec<String>,
    pub bytes: u64,
    pub state: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub update_pending: bool,
}

/// Reply to the UI-pipe `models list` verb.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsList {
    pub models_dir: String,
    pub repo: String,
    pub revision: String,
    pub components: Vec<ModelComponent>,
    pub full_bytes: u64,
    pub minimal_bytes: u64,
    /// Bytes still to download for BetterRecall Lite's set (plan 0.4.2 item 9).
    #[serde(default)]
    pub lite_bytes: u64,
    pub free_bytes: u64,
    pub downloading: bool,
    /// 0.4.3: model files the worker wanted but this PC left out (`cache\models-needed.json`),
    /// still not on disk. `models download needed` fetches them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needed: Vec<NeededModel>,
}

/// One component in [`ModelsList::needed`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeededModel {
    pub id: String,
    pub title: String,
    /// Files to fetch; all of the component's when it is not installed at all.
    pub files: Vec<String>,
    pub bytes: u64,
}

/// One streamed line of `models download <target>`.
/// `phase`: `"checking" | "downloading" | "done" | "cancelled" | "offline" | "failed"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsProgress {
    pub phase: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---- update page (R8, stage I5) ----

/// Reply to the UI-pipe `update status`, `update check`, and `update apply` verbs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub current_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    pub available: bool,
    pub can_install: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_url: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub published_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installer_bytes: Option<u64>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloaded_version: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "utc_timestamp::opt"
    )]
    pub last_check: Option<DateTime<Utc>>,
    pub auto: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_expires: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub trust_expiring_soon: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_signed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_signed_by: Option<String>,
}

/// One streamed line of `update download`.
/// `phase`: `"checking" | "downloading" | "verifying" | "done" | "cancelled" | "offline" | "failed"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub phase: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
