// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use chrono::{DateTime, Duration, Utc};
use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::json::{dotnet_base64, dotnet_float, utc_timestamp};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewAudioCapture {
    #[serde(with = "utc_timestamp")]
    pub ts: DateTime<Utc>,
    pub source: String,
    pub duration_ms: i32,
    pub text: String,
    pub language: String,
    pub app: String,
    #[serde(default)]
    pub fg_app: String,
}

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
    #[serde(default, skip_serializing_if = "is_false")]
    pub fresh: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub near_dup: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingInfo {
    pub model_id: String,
    pub revision: String,
    pub dim: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_revision: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text_only: bool,
}

impl EmbeddingInfo {
    pub fn text_identity(&self) -> &str {
        self.text_revision
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.revision)
    }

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
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub pending_new: i64,
    pub vectors: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioState {
    pub system: bool,
    pub mic: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_output_device: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_mic_device: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dropping: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub models_missing: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueState {
    pub pending: i32,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReplayTextReason {
    Failing,
    Starting,
    Behind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayTextStatus {
    pub reason: ReplayTextReason,
    pub unchecked_secs: i64,
    pub screens: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRecheck {
    pub borderless: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDrops {
    pub unchecked: i64,
    pub ocr_timeouts: i64,
    pub nsfw: i64,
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
    #[serde(default, skip_serializing_if = "is_false")]
    pub developer_mode_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reindex: Option<ReindexStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_yield: Option<crate::gpu_yield::GpuYieldStatus>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ocr_not_installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_drops: Option<CaptureDrops>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_text: Option<ReplayTextStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wgc_border: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_queue: Option<IndexQueueStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_engine: Option<NsfwEngineStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amd_ep: Option<AmdEpStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallbacks: Option<Vec<ActiveFallback>>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub excluded_visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveFallback {
    pub id: String,
    pub component: String,
    pub fallback: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub failures: u32,
    pub since_unix_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerFallbacks {
    pub generation: u64,
    pub active: Vec<ActiveFallback>,
}

pub const AMD_EP_DOWNLOADING: &str = "downloading";
pub const AMD_EP_DOWNLOADED: &str = "downloaded";
pub const AMD_EP_READY: &str = "ready";
pub const AMD_EP_FAILED: &str = "failed";
pub const AMD_EP_UNAVAILABLE: &str = "unavailable";
pub const AMD_EP_UNSUPPORTED: &str = "unsupported";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmdEpStatus {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl AmdEpStatus {
    pub fn new(state: &str, detail: Option<String>) -> Self {
        Self {
            state: state.to_string(),
            detail,
        }
    }

    pub fn load(path: &std::path::Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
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

impl ReplayClip {
    const LONGEST_MS: i64 = 600_000;

    pub fn overlaps(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> bool {
        let ms = match self.duration_ms {
            0 => Self::LONGEST_MS,
            d => i64::from(d),
        };
        self.ts >= from && self.ts - Duration::milliseconds(ms) <= to
    }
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OsIntegrityState {
    pub enabled: bool,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<String>,
    pub elapsed_ms: u64,
    pub rows: Vec<OsIntegrityRow>,
    pub critical_open: u32,
    pub warning_open: u32,
    pub info_open: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OsIntegrityRow {
    pub check: String,
    pub title: String,
    pub severity: String,
    pub state: String,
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
    pub fingerprint: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num: Option<i32>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<String>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replay_skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<CaptureBench>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchBench>,
    pub recommendations: Vec<Recommendation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_threads: Option<crate::cpu_threads::CpuThreadsBench>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<serde_json::Value>,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_embedding: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_precision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_head: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lanes: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingSwitchEstimate {
    pub captures: i64,
    pub eta_s: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrEntity {
    pub start: i32,
    pub length: i32,
    pub label: String,
    #[serde(serialize_with = "dotnet_float::ser_f32")]
    pub score: f32,
}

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrResult {
    pub lines: Vec<OcrLine>,
    pub engine: String,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub ms: f64,
    #[serde(default)]
    pub entities_missing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSegment {
    pub start_ms: i32,
    pub end_ms: i32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscribeResult {
    pub speech: bool,
    pub text: String,
    pub language: String,
    pub segments: Vec<TranscriptSegment>,
    pub ms: i64,
    #[serde(default)]
    pub speech_ms: i64,
}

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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub mem_mb: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenBench {
    pub device: String,
    pub image_tokens: i32,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub image_ms: f64,
}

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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub mem_mb: Option<f64>,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr: Option<Vec<OcrBenchRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whisper: Option<Vec<WhisperBenchRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ner: Option<Vec<NerBenchRow>>,
}

pub const OCR_BENCH_BR: &str = "br";
pub const OCR_BENCH_WINDOWS: &str = "windows";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrBenchRow {
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
    pub device: String,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub ms: f64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub mem_mb: Option<f64>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub languages_covered: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub meets_target: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub picked: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NerBenchRow {
    pub precision: String,
    pub device: String,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub ms: f64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub mem_mb: Option<f64>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub meets_target: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub picked: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WhisperBenchRow {
    pub model: String,
    pub device: String,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub rtf: f64,
    #[serde(serialize_with = "dotnet_float::ser_f64")]
    pub ms: f64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "dotnet_float::ser_opt_f64"
    )]
    pub mem_mb: Option<f64>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub checked: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub meets_target: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub picked: bool,
}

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
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_threads: Option<crate::cpu_threads::CpuThreadsBench>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_scores: Option<NsfwScores>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallbacks: Option<WorkerFallbacks>,
}

impl WorkerResponse {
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
            fallbacks: None,
        }
    }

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
            fallbacks: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrRetry {
    pub retried: bool,
    #[serde(default)]
    pub models_missing: Vec<String>,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsList {
    pub models_dir: String,
    pub repo: String,
    pub revision: String,
    pub components: Vec<ModelComponent>,
    pub full_bytes: u64,
    pub minimal_bytes: u64,
    #[serde(default)]
    pub lite_bytes: u64,
    #[serde(default)]
    pub variant_bytes: u64,
    pub free_bytes: u64,
    pub downloading: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needed: Vec<NeededModel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits_for_unmetered: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeededModel {
    pub id: String,
    pub title: String,
    pub files: Vec<String>,
    pub bytes: u64,
}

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
    #[serde(default, skip_serializing_if = "is_false")]
    pub waits_for_unmetered: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub metered_download: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub phase: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
