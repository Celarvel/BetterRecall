// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Data models and formatting helpers ported from `BetterRecall.Contracts` (`Models.cs`,
//! `Settings.cs`) and `BetterRecall.UI.Logic` (`ViewModels.cs`).

#![allow(dead_code)]

use crate::i18n::{tr, trf};
use chrono::{DateTime, Local, Timelike, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureKind {
    Screen,
    Audio,
    Replay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Hybrid,
    Text,
    Vector,
}

#[derive(Debug, Clone)]
pub struct CaptureMeta {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub monitor: i32,
    pub duration_ms: i32,
    pub has_thumb: bool,
    pub embedded: bool,
    pub site: String,
    pub replay_id: Option<String>,
    pub replay_offset_ms: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct CaptureDetail {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub text: String,
    pub has_thumb: bool,
    pub duration_s: Option<i32>,
    pub site: String,
    pub replay_id: Option<String>,
    pub replay_offset_ms: Option<i32>,
    pub fg_app: String,
}

pub fn audio_source_text(app: &str, fg_app: &str) -> String {
    let src = app_name(app.trim());
    let fg = app_name(fg_app.trim());
    if src.is_empty() {
        return String::new();
    }
    if fg.is_empty() || fg.eq_ignore_ascii_case(src) {
        return trf("Sound from {0}", &[&src]);
    }
    trf("Sound from {0} while {1} was in front", &[&src, &fg])
}

#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub q: String,
    pub limit: usize,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub app: Option<String>,
    pub site: Option<String>,
    pub kinds: Option<Vec<CaptureKind>>,
    pub mode: SearchMode,
}

impl SearchQuery {
    pub fn simple(q: impl Into<String>) -> Self {
        Self {
            q: q.into(),
            limit: 60,
            from: None,
            to: None,
            app: None,
            site: None,
            kinds: None,
            mode: SearchMode::Hybrid,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub score: f32,
    pub snippet: String,
    pub has_thumb: bool,
    pub duration_s: Option<i32>,
    pub cosine: Option<f32>,
    pub text_match: bool,
    pub weak: bool,
    pub site: String,
    pub replay_id: Option<String>,
    pub replay_offset_ms: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct SearchResponse {
    pub count: usize,
    pub truncated: bool,
    pub took_ms: u64,
    pub results: Vec<SearchHit>,
    pub degraded: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FacetCount {
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone)]
pub struct FacetsReply {
    pub apps: Vec<FacetCount>,
    pub sites: Vec<FacetCount>,
}

#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub q: String,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurgeScope {
    Id(String),
    App(String),
    Site(String),
    Range { from: DateTime<Utc>, to: DateTime<Utc> },
    Last(u32),
    All,
}

#[derive(Debug, Clone)]
pub struct PurgeConfirmReply {
    pub confirm: String,
    pub rows: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct ExportResult {
    pub count: usize,
    pub images: usize,
}

#[derive(Debug, Clone)]
pub struct PurgeAllResult {
    pub purged: usize,
    pub undeleted: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveUnlockMode {
    Hello,
    Password,
    Passphrase,
    /// Sweep 12 V30: `keyProtection` asks for a passphrase but the key is not wrapped by one
    /// yet; the next unlock sets it (Windows Hello confirms). Agent `unlockNeeds: newpassphrase`.
    NewPassphrase,
}

#[derive(Debug, Clone)]
pub struct DescribePreview {
    pub token: String,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub redacted: bool,
    pub capture_id: String,
    pub capture_title: String,
    pub capture_app: String,
    /// Redacted preview image bytes returned by the agent over the pipe (`None` in mock mode).
    pub bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct DescribeResult {
    pub text: String,
    pub provider: String,
    pub model: String,
    pub took_ms: u64,
}

/// Launcher time range filter (`ViewModels.cs: TimeRange`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeRange {
    Any,
    LastHour,
    Today,
    Last7Days,
    Last30Days,
}

impl TimeRange {
    pub const ALL: [Self; 5] = [
        Self::Any,
        Self::LastHour,
        Self::Today,
        Self::Last7Days,
        Self::Last30Days,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => tr("Any time"),
            Self::LastHour => tr("Last hour"),
            Self::Today => tr("Today"),
            Self::Last7Days => tr("Last 7 days"),
            Self::Last30Days => tr("Last 30 days"),
        }
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or(Self::Any)
    }

    pub fn bounds(self, now: DateTime<Utc>) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
        match self {
            Self::Any => (None, None),
            Self::LastHour => (Some(now - chrono::Duration::hours(1)), None),
            Self::Today => {
                let local = now.with_timezone(&Local);
                let midnight = local
                    .date_naive()
                    .and_hms_opt(0, 0, 0)
                    .and_then(|dt| dt.and_local_timezone(Local).earliest())
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|| now - chrono::Duration::hours(24));
                (Some(midnight), None)
            }
            Self::Last7Days => (Some(now - chrono::Duration::days(7)), None),
            Self::Last30Days => (Some(now - chrono::Duration::days(30)), None),
        }
    }
}

/// Launcher capture kind filter (`ViewModels.cs: KindFilter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindFilter {
    All,
    Screen,
    Audio,
}

impl KindFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Screen, Self::Audio];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => tr("Screen and audio"),
            Self::Screen => tr("Screen"),
            Self::Audio => tr("Audio"),
        }
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or(Self::All)
    }

    pub fn capture_kinds(self) -> Option<Vec<CaptureKind>> {
        match self {
            Self::All => None,
            Self::Screen => Some(vec![CaptureKind::Screen]),
            Self::Audio => Some(vec![CaptureKind::Audio]),
        }
    }
}

/// Search result sections in display order (`ViewModels.cs: ResultGroupKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResultGroupKind {
    Text,
    Visual,
    Audio,
    Replay,
}

impl ResultGroupKind {
    pub fn of(kind: CaptureKind, text_match: bool) -> Self {
        match kind {
            CaptureKind::Audio => Self::Audio,
            CaptureKind::Replay => Self::Replay,
            CaptureKind::Screen => {
                if text_match {
                    Self::Text
                } else {
                    Self::Visual
                }
            }
        }
    }

    pub fn header(self) -> &'static str {
        match self {
            Self::Text => tr("Text matches"),
            Self::Visual => tr("Visual matches"),
            Self::Audio => tr("Audio matches"),
            Self::Replay => tr("Replay matches"),
        }
    }
}

/// Search hit / timeline tile view model (`ViewModels.cs: CaptureItem`).
#[derive(Debug, Clone)]
pub struct CaptureItem {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub snippet: String,
    pub has_thumb: bool,
    pub duration_s: Option<i32>,
    pub is_weak: bool,
    pub site: String,
    pub replay_id: Option<String>,
    pub replay_offset_ms: Option<i32>,
    pub text_match: bool,
    pub query: String,
    pub ago: String,
}

impl CaptureItem {
    pub fn from_hit(h: &SearchHit, query: &str, now: DateTime<Utc>) -> Self {
        Self {
            id: h.id.clone(),
            ts: h.ts,
            kind: h.kind,
            app: h.app.clone(),
            title: h.title.clone(),
            snippet: h.snippet.clone(),
            has_thumb: h.has_thumb,
            duration_s: h.duration_s,
            is_weak: h.weak,
            site: h.site.clone(),
            replay_id: h.replay_id.clone(),
            replay_offset_ms: h.replay_offset_ms,
            text_match: h.text_match,
            query: query.to_string(),
            ago: format_relative_time(h.ts, now),
        }
    }

    pub fn from_meta(m: &CaptureMeta, now: DateTime<Utc>) -> Self {
        Self {
            id: m.id.clone(),
            ts: m.ts,
            kind: m.kind,
            app: m.app.clone(),
            title: m.title.clone(),
            snippet: String::new(),
            has_thumb: m.has_thumb,
            duration_s: (m.duration_ms > 0).then_some(((m.duration_ms as f64) / 1000.0).round() as i32),
            is_weak: false,
            site: m.site.clone(),
            replay_id: m.replay_id.clone(),
            replay_offset_ms: m.replay_offset_ms,
            text_match: false,
            query: String::new(),
            ago: format_relative_time(m.ts, now),
        }
    }

    pub fn group(&self) -> ResultGroupKind {
        ResultGroupKind::of(self.kind, self.text_match)
    }

    pub fn is_audio(&self) -> bool {
        self.kind == CaptureKind::Audio
    }

    pub fn is_replay(&self) -> bool {
        self.kind == CaptureKind::Replay && self.replay_id.is_some()
    }

    pub fn has_site(&self) -> bool {
        !self.site.is_empty()
    }

    pub fn has_image(&self) -> bool {
        self.kind != CaptureKind::Audio && self.has_thumb
    }

    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() {
            &self.app
        } else {
            &self.title
        }
    }

    pub fn badge_text(&self) -> &str {
        if !self.site.is_empty() {
            &self.site
        } else {
            app_name(&self.app)
        }
    }

    pub fn badge_initial(&self) -> String {
        self.badge_text()
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".to_string())
    }

    pub fn tile_text(&self) -> &str {
        if self.is_audio() {
            &self.snippet
        } else {
            ""
        }
    }

    pub fn time_text(&self) -> String {
        format_date_time_g(self.ts)
    }

    pub fn subtitle(&self) -> String {
        if self.title.trim().is_empty() {
            self.time_text()
        } else {
            format!("{} · {}", self.app, self.time_text())
        }
    }
}

/// One section of search results (`ViewModels.cs: ResultGroup`).
#[derive(Debug, Clone)]
pub struct ResultGroup {
    pub kind: ResultGroupKind,
    pub all: Vec<CaptureItem>,
    pub visible_count: usize,
}

impl ResultGroup {
    pub const PREVIEW: usize = 3;

    pub fn new(kind: ResultGroupKind, all: Vec<CaptureItem>) -> Self {
        let visible_count = all.len().min(Self::PREVIEW);
        Self {
            kind,
            all,
            visible_count,
        }
    }

    pub fn build(items: Vec<CaptureItem>) -> Vec<Self> {
        let mut buckets: [Vec<CaptureItem>; 4] = Default::default();
        for item in items {
            let idx = match item.group() {
                ResultGroupKind::Text => 0,
                ResultGroupKind::Visual => 1,
                ResultGroupKind::Audio => 2,
                ResultGroupKind::Replay => 3,
            };
            buckets[idx].push(item);
        }
        let kinds = [
            ResultGroupKind::Text,
            ResultGroupKind::Visual,
            ResultGroupKind::Audio,
            ResultGroupKind::Replay,
        ];
        kinds
            .into_iter()
            .zip(buckets)
            .filter(|(_, list)| !list.is_empty())
            .map(|(k, list)| Self::new(k, list))
            .collect()
    }

    pub fn visible(&self) -> &[CaptureItem] {
        &self.all[..self.visible_count.min(self.all.len())]
    }

    pub fn total(&self) -> usize {
        self.all.len()
    }

    pub fn has_more(&self) -> bool {
        self.visible_count < self.all.len()
    }

    pub fn show_all(&mut self) {
        self.visible_count = self.all.len();
    }

    pub fn remove_where<F: Fn(&CaptureItem) -> bool>(&mut self, pred: F) -> bool {
        let before = self.all.len();
        let was_expanded = self.visible_count > Self::PREVIEW;
        self.all.retain(|i| !pred(i));
        if self.all.len() == before {
            return false;
        }
        if was_expanded {
            self.visible_count = self.all.len();
        } else {
            self.visible_count = self.all.len().min(Self::PREVIEW);
        }
        true
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioState {
    pub system: bool,
    pub mic: bool,
    /// 0.4.6 A5 (F8): system audio is on but Windows has no active output device.
    pub no_output_device: bool,
    /// 0.4.6 A5 (F8): the microphone is on but Windows has no recording device.
    pub no_mic_device: bool,
    /// 0.4.6 A3: most speech of an open source is dropped (worker too slow).
    pub dropping: bool,
    /// 0.4.6 A4 (F7): the speech models are not installed.
    pub models_missing: bool,
}

impl AudioState {
    /// A5: audio is on in settings and a source has no device (the agent sets the flags only
    /// for wanted sources).
    pub fn no_device(&self) -> bool {
        self.no_output_device || self.no_mic_device
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueState {
    pub pending: i32,
}

#[derive(Debug, Clone)]
pub struct StoreStats {
    pub rows: i64,
    pub bytes: i64,
    pub thumb_bytes: i64,
    pub oldest: Option<DateTime<Utc>>,
    pub newest: Option<DateTime<Utc>>,
    pub pending_embeddings: i32,
    pub vectors: i64,
}

pub use br_contracts::ReindexStatus;

#[derive(Debug, Clone)]
pub struct AgentStatus {
    pub capturing: bool,
    pub paused: bool,
    pub paused_until: Option<DateTime<Utc>>,
    pub pause_reason: Option<String>,
    pub locked: bool,
    pub unlocked_until: Option<DateTime<Utc>>,
    pub audio: AudioState,
    pub queue: QueueState,
    pub device: String,
    pub store: StoreStats,
    pub retention_days: i32,
    pub hotkeys_failed: Vec<String>,
    pub warnings: Vec<String>,
    pub user_paused: bool,
    pub unlock_needs: String,
    /// Agent's reason text when the data key could not be loaded (`keylost`).
    pub pause_detail: Option<String>,
    /// The data belongs to another Windows account: no wipe action is offered.
    pub wrong_account: bool,
    /// True while `<home>\developer-mode-used` exists (Developer Mode was used on this PC).
    pub developer_mode_used: bool,
    /// 0.4.5: background re-OCR and re-embedding offer / progress.
    pub reindex: Option<ReindexStatus>,
    /// 0.4.5: BetterRecall gives the GPU to these programs (`governance.gpuYield`).
    pub gpu_yield: Option<br_contracts::GpuYieldStatus>,
    pub capture_drops: Option<br_contracts::CaptureDrops>,
    pub replay_text: Option<br_contracts::ReplayTextStatus>,
    pub index_queue: Option<br_contracts::IndexQueueStatus>,
    pub nsfw_engine: Option<br_contracts::NsfwEngineStatus>,
}

pub fn unchecked_drops_line(st: &AgentStatus) -> Option<String> {
    let n = st.capture_drops.as_ref().map_or(0, |d| d.unchecked);
    (n > 0).then(|| {
        crate::i18n::trn(
            n,
            "1 screen was not saved because text could not be checked in time",
            "{0} screens were not saved because text could not be checked in time",
        )
    })
}

pub fn index_queue_banner_visible(st: &AgentStatus) -> bool {
    !st.locked && st.index_queue.as_ref().is_some_and(|q| q.long)
}

pub fn index_queue_banner_text(st: &AgentStatus) -> String {
    let Some(q) = st.index_queue.as_ref() else {
        return String::new();
    };
    let n = format_int_commas(q.waiting_new);
    let mut parts = vec![match q.wait_secs.filter(|_| q.jobs_per_min.is_some_and(|r| r > 0.0)) {
        Some(wait) => trf(
            "About {0} captures are waiting to be indexed, so new captures take longer to show up in Timeline and Search (about {1}). To catch up faster, lower the performance setting, capture less often, or raise the screen change threshold.",
            &[&n, &crate::views::reindex::format_eta(wait)],
        ),
        None => trf(
            "About {0} captures are waiting to be indexed, so new captures take longer to show up in Timeline and Search. To catch up faster, lower the performance setting, capture less often, or raise the screen change threshold.",
            &[&n],
        ),
    }];
    if let Some(first) = st.gpu_yield.as_ref().and_then(|g| g.programs.first()) {
        let more = st.gpu_yield.as_ref().map_or(0, |g| g.programs.len() - 1);
        parts.push(if more == 0 {
            trf("GPU left to {0}.", &[&first.name])
        } else {
            trf("GPU left to {0} and {1} more.", &[&first.name, &more])
        });
    }
    if let Some(mut line) = unchecked_drops_line(st) {
        line.push('.');
        parts.push(line);
    }
    parts.join(" ")
}

/// Recovery code state (`recovery` verb).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecoveryStatus {
    pub set: bool,
    pub retry_after_s: i32,
}

#[derive(Debug, Clone)]
pub struct ReplayClip {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub duration_ms: i32,
    pub bytes: i64,
    pub encrypted: bool,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub ts: DateTime<Utc>,
    pub pipe: String,
    pub client_pid: i32,
    pub client_image: String,
    pub verb: String,
    pub result_count: i32,
    pub query_sha256: String,
}

#[derive(Debug, Clone)]
pub struct PasswordStatus {
    pub set: bool,
    pub hello_available: bool,
    pub retry_after_s: i32,
}

#[derive(Debug, Clone)]
pub struct AiUsage {
    pub day: String,
    pub requests: i32,
    pub tokens: i64,
    pub request_limit: i32,
    pub token_limit: i64,
}

#[derive(Debug, Clone)]
pub struct AiStatus {
    pub enabled: bool,
    pub key_set: bool,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub usage: Option<AiUsage>,
    pub local: bool,
}

#[derive(Debug, Clone)]
pub struct ChatSource {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub kind: CaptureKind,
    pub app: String,
    pub title: String,
    pub site: String,
    pub replay_id: Option<String>,
    pub replay_offset_ms: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
    pub messages: usize,
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub seq: usize,
    pub ts: DateTime<Utc>,
    pub role: String,
    pub text: String,
    pub sources: Vec<ChatSource>,
}

#[derive(Debug, Clone)]
pub struct ChatDetail {
    pub chat: ChatSummary,
    pub messages: Vec<ChatMessage>,
    pub approved: bool,
}

// ---- Bench models ----

#[derive(Debug, Clone)]
pub struct GpuInfo {
    pub name: String,
    pub vendor: String,
    pub integrated: bool,
    pub vram_mb: i64,
    pub luid: String,
    pub driver: String,
    pub codecs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NpuInfo {
    pub name: String,
    pub driver: String,
}

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub index: i32,
    pub width: i32,
    pub height: i32,
    pub refresh_hz: i32,
    pub adapter: String,
}

#[derive(Debug, Clone)]
pub struct HardwareInfo {
    pub cpu: String,
    pub cores: i32,
    pub threads: i32,
    pub ram_mb: i64,
    pub has_battery: bool,
    pub gpus: Vec<GpuInfo>,
    pub npu: Option<NpuInfo>,
    pub monitors: Vec<MonitorInfo>,
    pub os: String,
}

#[derive(Debug, Clone)]
pub struct BenchDevice {
    pub device: String,
    pub ep: String,
    pub ok: bool,
    pub image_ms: f64,
    pub text_ms: f64,
    pub cosine: f64,
    pub error: Option<String>,
    pub model: Option<String>,
    pub compile_ms: Option<f64>,
    /// The graphics adapter, when the PC has more than one (0.4.4-beta.hotfix1).
    pub adapter: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TokenBench {
    pub device: String,
    pub image_tokens: i32,
    pub image_ms: f64,
}

#[derive(Debug, Clone)]
pub struct BenchResult {
    pub chosen: String,
    pub devices: Vec<BenchDevice>,
    pub tokens: Vec<TokenBench>,
    pub nsfw: Vec<br_contracts::NsfwBenchRow>,
}

#[derive(Debug, Clone)]
pub struct EncoderBench {
    pub adapter: String,
    pub codec: String,
    pub api: String,
    pub layout: String,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub ok: bool,
    pub encode_ms_p95: f64,
    pub cpu_percent: f64,
    pub working_set_mb: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CaptureBench {
    pub tick_ms: f64,
    pub keyframe_encode_ms: f64,
    pub cross_adapter_ms: f64,
    pub keyframe_encoder: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SearchBench {
    pub rows: i64,
    pub vector_ms: f64,
    pub hybrid_ms: f64,
}

#[derive(Debug, Clone)]
pub struct Recommendation {
    pub key: String,
    pub value: String,
    pub current: String,
    pub reason: String,
    pub args: Vec<String>,
    pub needs_confirm: bool,
}

#[derive(Debug, Clone)]
pub struct BenchReport {
    pub ts: DateTime<Utc>,
    pub took_ms: i64,
    pub hardware: HardwareInfo,
    pub inference: Option<BenchResult>,
    pub encoders: Vec<EncoderBench>,
    pub capture: Option<CaptureBench>,
    pub search: Option<SearchBench>,
    pub recommendations: Vec<Recommendation>,
}

// ---- Models & Update ----

#[derive(Debug, Clone)]
pub struct ModelComponent {
    pub id: String,
    pub title: String,
    pub description: String,
    pub sets: Vec<String>,
    pub bytes: i64,
    pub state: String,
    pub update_pending: bool,
}

#[derive(Debug, Clone)]
pub struct ModelsList {
    pub models_dir: String,
    pub repo: String,
    pub revision: String,
    pub components: Vec<ModelComponent>,
    pub full_bytes: i64,
    pub minimal_bytes: i64,
    pub lite_bytes: i64,
    pub free_bytes: i64,
    pub downloading: bool,
    /// 0.4.3: model files the worker wanted but this PC left out; `models download needed`.
    pub needed: Vec<NeededModel>,
}

/// One component in [`ModelsList::needed`].
#[derive(Debug, Clone)]
pub struct NeededModel {
    pub id: String,
    pub title: String,
    pub bytes: i64,
}

impl ModelsList {
    /// 0.4.3: what the Home banner and the Models page bar say is needed, e.g.
    /// `Text recognition (PaddleOCR), 12.4 MB`.
    pub fn needed_text(&self) -> Option<String> {
        if self.needed.is_empty() {
            return None;
        }
        let names: Vec<&str> = self.needed.iter().map(|n| n.title.as_str()).collect();
        let bytes: i64 = self.needed.iter().map(|n| n.bytes).sum();
        Some(format!("{}, {}", names.join(", "), format_bytes(bytes)))
    }

    /// Sweep 12 V39: the list is loaded and no search (embedding) model is complete, so
    /// captures are never indexed and nothing can be found. An empty list (not loaded yet, or
    /// the agent is not running) says nothing.
    pub fn search_models_missing(&self) -> bool {
        !self.components.is_empty()
            && !self.components.iter().any(|c| {
                (c.id == "embedder" || c.id.starts_with("embeddinggemma")) && c.state == "complete"
            })
    }
}

/// Banner text for `ModelsList::search_models_missing` (Timeline and Search).
pub const SEARCH_MODELS_MISSING_TITLE: &str = "Search models are not installed";
pub const SEARCH_MODELS_MISSING_TEXT: &str = "Captures are not indexed, so the timeline and search stay empty. Download the models in Settings > Inference & Performance > Models.";

#[derive(Debug, Clone)]
pub struct UpdateStatus {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub available: bool,
    pub can_install: bool,
    pub reason: Option<String>,
    pub notes_url: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub installer_bytes: Option<i64>,
    pub state: String,
    pub downloaded_version: Option<String>,
    pub last_check: Option<DateTime<Utc>>,
    pub auto: bool,
    pub error: Option<String>,
    pub trust_version: Option<u64>,
    pub trust_expires: Option<String>,
    pub trust_expiring_soon: bool,
    pub installed_signed_by: Option<String>,
    pub latest_signed_by: Option<String>,
}

// ---- Settings (ported from BetterRecall.Contracts/Settings.cs) ----

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureSettings {
    pub consented: bool,
    pub enabled: bool,
    pub interval_ms: i32,
    pub monitors: Vec<i32>,
    pub max_width: i32,
    pub dhash_threshold: i32,
    pub dirty_min_percent: f64,
    pub event_triggers: bool,
    pub pause_on_fullscreen: bool,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            consented: false,
            enabled: true,
            interval_ms: 2000,
            monitors: Vec::new(),
            max_width: 1280,
            dhash_threshold: 6,
            dirty_min_percent: 15.0,
            event_triggers: true,
            pause_on_fullscreen: true,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyframeSettings {
    pub enabled: bool,
    pub format: String,
    pub quality: i32,
    pub thumb_cache_mb: i32,
}

impl Default for KeyframeSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            format: "avif".to_string(),
            quality: 75,
            thumb_cache_mb: 64,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplaySettings {
    pub enabled: bool,
    pub seconds: i32,
    pub fps: i32,
    pub bitrate_kbps: i32,
    pub audio: bool,
    pub encoder: String,
    pub encoder_adapter: String,
    pub layout: String,
    pub resolution: String,
    pub scale_percent: i32,
    pub during_fullscreen: bool,
    pub encrypt_exports: bool,
    pub export_dir: String,
    pub notify: bool,
    pub searchable: bool,
    pub sample_seconds: i32,
}

impl Default for ReplaySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            seconds: 120,
            fps: 30,
            bitrate_kbps: 6000,
            audio: true,
            encoder: "auto".to_string(),
            encoder_adapter: "auto".to_string(),
            layout: "composited".to_string(),
            resolution: "native".to_string(),
            scale_percent: 100,
            during_fullscreen: true,
            encrypt_exports: true,
            export_dir: String::new(),
            notify: true,
            searchable: true,
            sample_seconds: 5,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IndexSettings {
    pub dim: i32,
    pub weak_match_below: f64,
}

impl Default for IndexSettings {
    fn default() -> Self {
        Self {
            dim: 768,
            weak_match_below: 0.65,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RetentionSettings {
    pub days: i32,
    pub progressive_after_days: i32,
    pub progressive_over_days: i32,
}

impl Default for RetentionSettings {
    fn default() -> Self {
        Self {
            days: 30,
            progressive_after_days: 7,
            progressive_over_days: 30,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StorageSettings {
    pub min_free_gb: i32,
    pub max_gb: i32,
    pub overwrite: bool,
}

impl Default for StorageSettings {
    fn default() -> Self {
        Self {
            min_free_gb: 25,
            max_gb: 20,
            overwrite: false,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioSettings {
    pub system: bool,
    pub mic: bool,
    pub language: String,
    pub max_segment_s: i32,
    pub whisper_model: String,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            system: false,
            mic: false,
            language: "auto".to_string(),
            max_segment_s: 30,
            whisper_model: "auto".to_string(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrivacySettings {
    pub deny_processes: Vec<String>,
    pub deny_path_prefixes: Vec<String>,
    pub deny_title_patterns: Vec<String>,
    pub honor_display_affinity: bool,
    pub pause_on_lock: bool,
    pub browser_badge_detection: bool,
    pub nsfw_filter: bool,
    pub nsfw_level: String,
    pub nsfw_threshold: f64,
    pub nsfw_precision: String,
    pub nsfw_device: String,
    pub nsfw_gpu_adapter: String,
    pub panic_purge_minutes: i32,
    pub record_site: bool,
    pub search_history: bool,
    pub search_history_max: i32,
    pub redact_passwords: bool,
    pub redact_cards: bool,
    pub redact_ids: bool,
    pub redact_birth_dates: bool,
    pub redact_emails: bool,
    pub redact_phones: bool,
    pub redact_names: bool,
    pub redact_addresses: bool,
}

impl Default for PrivacySettings {
    fn default() -> Self {
        Self {
            deny_processes: [
                "1Password.exe",
                "Bitwarden.exe",
                "KeePass.exe",
                "KeePassXC.exe",
                "Dashlane.exe",
                "LastPass.exe",
                "ProtonPass.exe",
                "Enpass.exe",
                "RoboForm.exe",
                "mstsc.exe",
                "VMConnect.exe",
                "msrdc.exe",
                "Windows365.exe",
                "CredentialUIBroker.exe",
                "consent.exe",
                "LogonUI.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            deny_path_prefixes: Vec::new(),
            deny_title_patterns: [
                "InPrivate",
                "Incognito",
                "Private Browsing",
                "Private browsing",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            honor_display_affinity: true,
            pause_on_lock: true,
            browser_badge_detection: true,
            nsfw_filter: true,
            nsfw_level: "strongest".to_string(),
            nsfw_threshold: 0.8,
            nsfw_precision: "auto".to_string(),
            nsfw_device: "auto".to_string(),
            nsfw_gpu_adapter: "auto".to_string(),
            panic_purge_minutes: 0,
            record_site: true,
            search_history: true,
            search_history_max: 100,
            redact_passwords: true,
            redact_cards: true,
            redact_ids: true,
            redact_birth_dates: true,
            redact_emails: false,
            redact_phones: false,
            redact_names: false,
            redact_addresses: false,
        }
    }
}

/// Resolves UI `inference.imageTokens` (0 = Automatic) using `br_core::Recommender::pick_image_tokens`.
pub fn resolve_ui_image_tokens(settings: &Settings, report: Option<&BenchReport>) -> i32 {
    if matches!(settings.inference.image_tokens, 70 | 140 | 280) {
        return settings.inference.image_tokens;
    }
    let Some(rep) = report else {
        return br_contracts::IMAGE_TOKEN_FALLBACK;
    };
    let Some(ref inf) = rep.inference else {
        return br_contracts::IMAGE_TOKEN_FALLBACK;
    };
    let dev_setting = settings.inference.device.trim();
    let device = if dev_setting.is_empty() || dev_setting.eq_ignore_ascii_case("auto") {
        inf.chosen.as_str()
    } else {
        dev_setting
    };
    if device.trim().is_empty() || device.eq_ignore_ascii_case("none") {
        return br_contracts::IMAGE_TOKEN_FALLBACK;
    }
    let all_monitors = (rep.hardware.monitors.len() as i32).max(1);
    let monitors = if settings.capture.monitors.is_empty() {
        all_monitors
    } else {
        let distinct: std::collections::HashSet<i32> =
            settings.capture.monitors.iter().copied().collect();
        let n = if !rep.hardware.monitors.is_empty() {
            distinct
                .iter()
                .filter(|&&i| rep.hardware.monitors.iter().any(|m| m.index == i))
                .count() as i32
        } else {
            distinct.len() as i32
        };
        n.max(1)
    };
    let kps = br_core::Recommender::expected_keyframes_per_second(
        monitors,
        settings.capture.interval_ms,
    );
    let rows: Vec<br_contracts::TokenBench> = inf
        .tokens
        .iter()
        .map(|t| br_contracts::TokenBench {
            device: t.device.clone(),
            image_tokens: t.image_tokens,
            image_ms: t.image_ms,
        })
        .collect();
    br_core::Recommender::pick_image_tokens(&rows, device, kps)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InferenceSettings {
    pub device: String,
    pub runtime: String,
    pub gpu_adapter: String,
    pub model_dir: String,
    pub image_tokens: i32,
    pub idle_exit_s: i32,
    pub fake: bool,
    /// `full` or `lite` (plan 0.4.2 item 9).
    pub edition: String,
    /// 0.4.4 `npuElseCpu`, `igpuOnAcOnly` or `npuElseWindowsOcr`.
    pub laptop_mode: String,
    /// 0.4.5 `inference.cpuThreads`: 0 is Auto.
    pub cpu_threads: i32,
    /// 0.4.5 part3 `inference.embeddingPrecision`: `auto`, `fp16` or `int8`.
    pub embedding_precision: String,
    pub embedding_model: String,
    /// 0.4.5-beta.part3.hf1 `inference.nerPrecision`: `auto`, `full` or `int8`.
    pub ner_precision: String,
    pub residency_enabled: bool,
}

impl Default for InferenceSettings {
    fn default() -> Self {
        Self {
            device: "auto".to_string(),
            runtime: "auto".to_string(),
            gpu_adapter: "auto".to_string(),
            model_dir: String::new(),
            image_tokens: 0,
            idle_exit_s: 120,
            fake: false,
            edition: "full".to_string(),
            laptop_mode: "npuElseCpu".to_string(),
            cpu_threads: 0,
            embedding_precision: "auto".to_string(),
            embedding_model: "auto".to_string(),
            ner_precision: "auto".to_string(),
            residency_enabled: false,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GovernanceSettings {
    pub eco_qos: bool,
    pub defer_cpu_percent: i32,
    pub defer_gpu_percent: i32,
    pub pause_on_battery: bool,
    /// 0.4.5 (`br_contracts::GPU_YIELD_MODES`).
    pub gpu_yield: String,
}

impl Default for GovernanceSettings {
    fn default() -> Self {
        Self {
            eco_qos: true,
            defer_cpu_percent: 70,
            defer_gpu_percent: 60,
            pause_on_battery: true,
            gpu_yield: "cpu".to_string(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SecuritySettings {
    pub exclude_own_windows: bool,
    pub require_unlock: bool,
    pub unlock_timeout_min: i32,
    pub foreground_relock_min: i32,
    pub background_relock_min: i32,
    pub memory_isolation: bool,
    pub lock_on_session_lock: bool,
    pub key_protection: String,
    pub unlock_method: String,
    pub os_integrity: bool,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            exclude_own_windows: true,
            require_unlock: true,
            unlock_timeout_min: 15,
            foreground_relock_min: 30,
            background_relock_min: 0,
            memory_isolation: true,
            lock_on_session_lock: true,
            key_protection: "auto".to_string(),
            unlock_method: "hello".to_string(),
            os_integrity: false,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HotkeySettings {
    pub search: String,
    pub pause: String,
    pub replay: String,
    pub panic: String,
    pub timeline: String,
    pub home: String,
    pub lock: String,
}

impl Default for HotkeySettings {
    fn default() -> Self {
        Self {
            search: "Ctrl+Alt+Space".to_string(),
            pause: "Ctrl+Alt+P".to_string(),
            replay: "Ctrl+Alt+R".to_string(),
            panic: "Ctrl+Alt+Shift+X".to_string(),
            timeline: String::new(),
            home: String::new(),
            lock: String::new(),
        }
    }
}

impl HotkeySettings {
    pub fn get(&self, action: &str) -> &str {
        match action {
            "search" => &self.search,
            "pause" => &self.pause,
            "replay" => &self.replay,
            "panic" => &self.panic,
            "timeline" => &self.timeline,
            "home" => &self.home,
            "lock" => &self.lock,
            _ => "",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IpcSettings {
    pub enabled: bool,
    pub pipe_name: String,
    pub allow_control: bool,
    pub allow_purge: bool,
    pub allow_thumbnails: bool,
    pub allow_clients: Vec<String>,
    pub require_unlocked: bool,
    pub max_results: i32,
    pub default_results: i32,
    pub max_response_bytes: i32,
    pub max_search_per_minute: i32,
    pub max_pause_s: i32,
    pub idle_timeout_s: i32,
}

impl Default for IpcSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            pipe_name: "BetterRecall".to_string(),
            allow_control: false,
            allow_purge: false,
            allow_thumbnails: false,
            allow_clients: Vec::new(),
            require_unlocked: true,
            max_results: 50,
            default_results: 10,
            max_response_bytes: 262_144,
            max_search_per_minute: 60,
            max_pause_s: 86_400,
            idle_timeout_s: 300,
        }
    }
}

/// One program with stored "Always" approvals (MCP page, 0.4.2 item 7.3).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpStandingApproval {
    /// `signer:<subject>|<file>` or `sha256:<hex>`.
    pub client: String,
    /// The verified program as the prompt showed it.
    pub display: String,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpSettings {
    pub enabled: bool,
    /// 0.4.2 item 7.1: send the stored keyframe (longest side 2048) instead of a 768 px thumb.
    pub full_images: bool,
    /// 0.4.2 item 7.2: skip approval prompts (image tools, pause and settings still ask).
    pub bypass_permissions: bool,
    /// 0.4.2 item 7.3: per-tool switches; a missing entry means the catalog default.
    pub tools: std::collections::BTreeMap<String, bool>,
}

impl McpSettings {
    pub fn tool_on(&self, name: &str) -> bool {
        br_contracts::mcp_tools::mcp_tool(name)
            .is_some_and(|d| self.tools.get(d.name).copied().unwrap_or(d.default_on))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LogSettings {
    pub level: String,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            level: "error".to_string(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UiSettings {
    pub theme: String,
    pub catppuccin_accent: String,
    /// UI language: "auto" or a code from `br_contracts::settings::UI_LANGUAGES`.
    pub language: String,
    pub search_always_on_top: bool,
    pub start_minimized: bool,
    /// Version whose onboarding or "What's new" was last finished or skipped.
    pub onboarded: String,
    /// Version that last showed the donation prompt by itself.
    pub donate_shown: String,
    /// "Don't show this again" on the donation prompt.
    pub donate_hidden: bool,
    /// 0.4.5: collapsed Settings sections, comma-separated section ids.
    pub settings_collapsed: String,
    /// 0.4.5-beta.part3.hf1: closed notices, comma-separated notice ids.
    pub notices_hidden: String,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            catppuccin_accent: "mauve".to_string(),
            language: "auto".to_string(),
            search_always_on_top: true,
            start_minimized: true,
            onboarded: String::new(),
            donate_shown: String::new(),
            donate_hidden: false,
            settings_collapsed: String::new(),
            notices_hidden: String::new(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OcrSettings {
    pub enabled: bool,
    pub engine: String,
    pub languages: String,
    pub device: String,
    pub model: String,
    pub precision: String,
}

impl Default for OcrSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            engine: "onnx".to_string(),
            languages: "auto".to_string(),
            device: "auto".to_string(),
            model: "auto".to_string(),
            precision: "auto".to_string(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiSettings {
    pub enabled: bool,
    pub provider: String,
    pub endpoint: String,
    pub model: String,
    pub share: String,
    pub chat_max_hits: i32,
    pub chat_max_images: i32,
    pub daily_requests: i32,
    pub daily_tokens: i64,
    pub chat_history: bool,
    pub full_images: bool,
    pub bypass_permissions: bool,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "gemini".to_string(),
            endpoint: String::new(),
            model: String::new(),
            share: "textImages".to_string(),
            chat_max_hits: 8,
            chat_max_images: 3,
            daily_requests: 200,
            daily_tokens: 500_000,
            chat_history: true,
            full_images: false,
            bypass_permissions: false,
        }
    }
}

impl AiSettings {
    pub fn effective_endpoint(&self) -> String {
        let trimmed = self.endpoint.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        match self.provider.as_str() {
            "openai-compatible" => "https://api.openai.com/v1".to_string(),
            "claude" => "https://api.anthropic.com".to_string(),
            _ => "https://generativelanguage.googleapis.com".to_string(),
        }
    }

    pub fn effective_model(&self) -> String {
        let trimmed = self.model.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        match self.provider.as_str() {
            "openai-compatible" => "gpt-6-luna".to_string(),
            "claude" => "claude-opus-5-5".to_string(),
            _ => "gemini-3.8-flash".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateSettings {
    pub auto: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeveloperSettings {
    pub mode: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerformanceSettings {
    pub mode: String,
    pub battery_mode: String,
    pub custom: Vec<String>,
}

impl Default for PerformanceSettings {
    fn default() -> Self {
        Self {
            mode: "normal".to_string(),
            battery_mode: "low".to_string(),
            custom: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EffectiveSettingsReply {
    pub settings: Settings,
    pub sources: std::collections::HashMap<String, String>,
    pub active_mode: String,
    pub on_battery: bool,
    pub has_battery: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerformanceEstimateReply {
    pub per_mode: std::collections::HashMap<String, u64>,
    pub hours: f64,
    pub captures: i64,
    pub hwcheck_weak: bool,
    pub bench_duty: Option<f64>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub capture: CaptureSettings,
    pub keyframes: KeyframeSettings,
    pub replay: ReplaySettings,
    pub index: IndexSettings,
    pub retention: RetentionSettings,
    pub storage: StorageSettings,
    pub audio: AudioSettings,
    pub privacy: PrivacySettings,
    pub inference: InferenceSettings,
    pub governance: GovernanceSettings,
    pub performance: PerformanceSettings,
    pub security: SecuritySettings,
    pub hotkeys: HotkeySettings,
    pub ipc: IpcSettings,
    pub mcp: McpSettings,
    pub log: LogSettings,
    pub ui: UiSettings,
    pub ocr: OcrSettings,
    pub ai: AiSettings,
    pub update: UpdateSettings,
    pub developer: DeveloperSettings,
}

impl Settings {
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        Some(match key {
            "capture.consented" => self.capture.consented,
            "capture.enabled" => self.capture.enabled,
            "capture.eventTriggers" => self.capture.event_triggers,
            "capture.pauseOnFullscreen" => self.capture.pause_on_fullscreen,
            "keyframes.enabled" => self.keyframes.enabled,
            "replay.enabled" => self.replay.enabled,
            "replay.audio" => self.replay.audio,
            "replay.duringFullscreen" => self.replay.during_fullscreen,
            "replay.encryptExports" => self.replay.encrypt_exports,
            "replay.notify" => self.replay.notify,
            "replay.searchable" => self.replay.searchable,
            "storage.overwrite" => self.storage.overwrite,
            "audio.system" => self.audio.system,
            "audio.mic" => self.audio.mic,
            "privacy.honorDisplayAffinity" => self.privacy.honor_display_affinity,
            "privacy.pauseOnLock" => self.privacy.pause_on_lock,
            "privacy.browserBadgeDetection" => self.privacy.browser_badge_detection,
            "privacy.nsfwFilter" => self.privacy.nsfw_filter,
            "privacy.recordSite" => self.privacy.record_site,
            "privacy.searchHistory" => self.privacy.search_history,
            "privacy.redactPasswords" => self.privacy.redact_passwords,
            "privacy.redactCards" => self.privacy.redact_cards,
            "privacy.redactIds" => self.privacy.redact_ids,
            "privacy.redactBirthDates" => self.privacy.redact_birth_dates,
            "privacy.redactEmails" => self.privacy.redact_emails,
            "privacy.redactPhones" => self.privacy.redact_phones,
            "privacy.redactNames" => self.privacy.redact_names,
            "privacy.redactAddresses" => self.privacy.redact_addresses,
            "inference.fake" => self.inference.fake,
            "developer.mode" => self.developer.mode,
            "governance.ecoQos" => self.governance.eco_qos,
            "governance.pauseOnBattery" => self.governance.pause_on_battery,
            "security.excludeOwnWindows" => self.security.exclude_own_windows,
            "security.requireUnlock" => self.security.require_unlock,
            "security.memoryIsolation" => self.security.memory_isolation,
            "security.lockOnSessionLock" => self.security.lock_on_session_lock,
            "security.osIntegrity" => self.security.os_integrity,
            "ipc.enabled" => self.ipc.enabled,
            "ipc.allowControl" => self.ipc.allow_control,
            "ipc.allowPurge" => self.ipc.allow_purge,
            "ipc.allowThumbnails" => self.ipc.allow_thumbnails,
            "ipc.requireUnlocked" => self.ipc.require_unlocked,
            "mcp.enabled" => self.mcp.enabled,
            "mcp.fullImages" => self.mcp.full_images,
            "mcp.bypassPermissions" => self.mcp.bypass_permissions,
            "ai.fullImages" => self.ai.full_images,
            "ai.bypassPermissions" => self.ai.bypass_permissions,
            k if k.starts_with("mcp.tools.") => self.mcp.tool_on(&k["mcp.tools.".len()..]),
            "ui.searchAlwaysOnTop" => self.ui.search_always_on_top,
            "ui.startMinimized" => self.ui.start_minimized,
            "ui.donateHidden" => self.ui.donate_hidden,
            "ocr.enabled" => self.ocr.enabled,
            "ai.enabled" => self.ai.enabled,
            "ai.chatHistory" => self.ai.chat_history,
            "update.auto" => self.update.auto,
            _ => return None,
        })
    }
}

// ---------------- Formatting helpers matching WinUI StatusText / PauseControl ----------------

pub fn format_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes.max(0) as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{:.0} {}", v, UNITS[i])
    } else {
        let rounded = (v * 10.0).round() / 10.0;
        if (rounded.fract()).abs() < 1e-6 {
            format!("{:.0} {}", rounded, UNITS[i])
        } else {
            format!("{} {}", crate::i18n::decimal(rounded, 1), UNITS[i])
        }
    }
}

/// Integer with the Regional Format digit grouping (`12,345` in en-US).
pub fn format_int_commas(n: i64) -> String {
    crate::i18n::group_int(n)
}

/// Short date in the Regional Format (en-US `M/d/yyyy`, e.g. `11/25/2026`).
pub fn format_short_date(ts: DateTime<Utc>) -> String {
    crate::i18n::local_short_date(ts)
}

/// Short date in the Regional Format from a local `NaiveDate`.
pub fn format_short_naive_date(d: chrono::NaiveDate) -> String {
    crate::i18n::short_date(d)
}

/// Long date + short time in the Regional Format (en-US
/// `Saturday, November 28, 2026 7:10 PM`), like .NET `ToLocalTime().ToString("f")`.
pub fn format_full_date_time_f(ts: DateTime<Utc>) -> String {
    crate::i18n::local_full_date_time(ts)
}

/// An hour `0..=23` as a short time in the Regional Format (en-US `12:00 AM`, `8:00 AM`),
/// matching `TimelineViewModel.HourLabel`.
pub fn format_hour_label(hour: u32) -> String {
    crate::i18n::short_time(hour % 24, 0)
}

/// Parse a replay navigation parameter `<id>@<ms>` (matching `ReplayLink.TryParse`).
pub fn parse_replay_link(param: &str) -> Option<(String, i32)> {
    let idx = param.rfind('@')?;
    if idx == 0 {
        return None;
    }
    let id = param[..idx].to_string();
    let ms = param[idx + 1..].parse::<i32>().ok()?.max(0);
    Some((id, ms))
}

/// Short time in the Regional Format (en-US `h:mm AM/PM`, e.g. `8:35 PM`).
pub fn format_short_time(ts: DateTime<Utc>) -> String {
    crate::i18n::local_short_time(ts)
}

pub fn pause_reason_text(reason: Option<&str>) -> &'static str {
    match reason.unwrap_or("user") {
        "battery" => tr("on battery"),
        "consent" => tr("waiting for your consent"),
        "denylist" => tr("private window"),
        "fullscreen" => tr("full-screen app"),
        "ipc" => tr("by a script"),
        "mcp" => tr("by an AI app"),
        "keylocked" => tr("waiting for passphrase"),
        "storeerror" => tr("storage could not be opened, retrying"),
        "keylost" => tr("data key missing, purge all in Danger zone to start over"),
        "lock" => tr("session locked"),
        "panic" => tr("after panic, unlock to resume"),
        "storage" => tr("storage limit"),
        _ => tr("by you"),
    }
}

pub fn device_display_text(device: &str) -> &str {
    if device.is_empty() || device.eq_ignore_ascii_case("none") {
        tr("Not loaded")
    } else {
        device
    }
}

pub fn is_user_paused(st: &AgentStatus) -> bool {
    st.user_paused
        || (st.paused && matches!(st.pause_reason.as_deref(), Some("user" | "ipc" | "mcp")))
}

/// Sweep 11: the panic pause ends only by unlocking; the Pause button then reads "Resume" and
/// stays disabled (the Lock button says Unlock).
pub fn is_panic_paused(st: &AgentStatus) -> bool {
    st.paused && st.pause_reason.as_deref() == Some("panic")
}

pub fn pause_button_label(st: &AgentStatus) -> &'static str {
    if is_user_paused(st) || is_panic_paused(st) {
        tr("Resume")
    } else {
        tr("Pause")
    }
}

/// First two status parts: capture state and lock state (matches `PauseControl.StateParts`).
pub fn status_state_parts(st: &AgentStatus, now: DateTime<Utc>) -> Vec<String> {
    let mut parts = Vec::with_capacity(2);
    if st.paused {
        let reason = pause_reason_text(st.pause_reason.as_deref());
        // MCP pause: "Paused by Claude, until 3:05 PM" (plan 0.4.2 item 7.3).
        if st.pause_reason.as_deref() == Some("mcp")
            && let Some(by) = st.pause_detail.as_deref()
        {
            match st.paused_until.filter(|u| *u > now) {
                Some(until) => parts.push(trf("{0}, until {1}", &[&by, &format_short_time(until)])),
                None => parts.push(by.to_string()),
            }
        } else if let Some(until) = st.paused_until
            && until > now
        {
            parts.push(trf("Paused: {0}, until {1}", &[&reason, &format_short_time(until)]));
        } else {
            parts.push(trf("Paused: {0}", &[&reason]));
        }
    } else {
        parts.push(if st.capturing {
            tr("Capturing").to_string()
        } else {
            tr("Not capturing").to_string()
        });
    }

    if st.locked {
        parts.push(tr("Locked").to_string());
    } else if let Some(u) = st.unlocked_until {
        parts.push(trf("Unlocked until {0}", &[&format_short_time(u)]));
    } else {
        parts.push(tr("Unlocked").to_string());
    }
    parts
}

/// Detail parts for the bottom StatusBar, filtered by window width as in `StatusText.Fit`.
pub fn status_detail_parts(st: &AgentStatus, window_width: f32) -> Vec<String> {
    let mut parts = Vec::new();
    if window_width >= 700.0 && st.audio.dropping {
        // 0.4.6 A3: replaces the audio part while most speech is dropped.
        parts.push(tr("Audio: most dropped").to_string());
    } else if window_width >= 700.0 && (st.audio.system || st.audio.mic) {
        parts.push(match (st.audio.system, st.audio.mic) {
            (true, true) => tr("System audio and microphone").to_string(),
            (true, false) => tr("System audio").to_string(),
            (false, true) => tr("Microphone").to_string(),
            (false, false) => unreachable!(),
        });
    }
    if window_width >= 700.0 && st.audio.no_device() {
        parts.push(tr("No audio device").to_string());
    }
    // 0.4.6 A4: audio on (hand edit, or models removed) while the speech models are missing.
    if window_width >= 700.0 && st.audio.models_missing && (st.audio.system || st.audio.mic) {
        parts.push(tr("Audio models missing").to_string());
    }
    parts.push(trf("Device: {0}", &[&device_display_text(&st.device)]));
    if st.locked {
        return parts;
    }
    if window_width >= 800.0 && st.queue.pending > 0 {
        parts.push(trf("{0} waiting", &[&format_int_commas(i64::from(st.queue.pending))]));
    }
    if window_width >= 1000.0 {
        parts.push(trf(
            "{0} captures, {1}",
            &[&format_int_commas(st.store.rows), &format_bytes(st.store.bytes)],
        ));
    }
    parts
}

/// All status parts joined with `"  ·  "` for `LauncherWindow` footer bar (`StatusText.Describe`).
pub fn status_full_parts(st: &AgentStatus, now: DateTime<Utc>) -> Vec<String> {
    let mut parts = status_state_parts(st, now);
    parts.extend(status_detail_parts(st, 2000.0));
    parts
}

/// Strip trailing `.exe` (case-insensitive), matching `CaptureItem.AppName`.
pub fn app_name(app: &str) -> &str {
    if app.len() >= 4 && app[app.len() - 4..].eq_ignore_ascii_case(".exe") {
        &app[..app.len() - 4]
    } else {
        app
    }
}

/// Short date + short time in the Regional Format, like `ToLocalTime().ToString("g")`.
pub fn format_date_time_g(ts: DateTime<Utc>) -> String {
    crate::i18n::local_short_date_time(ts)
}

/// Short date + time with seconds in the Regional Format, like `ToLocalTime().ToString("G")`
/// (en-US `11/25/2026 8:35:12 PM`).
pub fn format_date_time_upper_g(ts: DateTime<Utc>) -> String {
    let local = ts.with_timezone(&Local);
    format!(
        "{} {}",
        crate::i18n::short_date(local.date_naive()),
        crate::i18n::long_time(local.hour(), local.minute(), local.second())
    )
}

/// Duration formatted as `m:ss` or `h:mm:ss`, matching `StatusText.FormatDuration`.
pub fn format_duration(ms: i32) -> String {
    let total_s = (ms.max(0) / 1000) as u64;
    let h = total_s / 3600;
    let m = (total_s % 3600) / 60;
    let s = total_s % 60;
    if h >= 1 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Relative time (`just now`, `5m ago`, `3h ago`, `6d ago`, else `M/d/yyyy`), matching `RelativeTime.Of`.
pub fn format_relative_time(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - ts).num_seconds();
    if secs < 60 {
        tr("just now").to_string()
    } else if secs < 3600 {
        trf("{0}m ago", &[&(secs / 60)])
    } else if secs < 86_400 {
        trf("{0}h ago", &[&(secs / 3600)])
    } else if secs < 30 * 86_400 {
        trf("{0}d ago", &[&(secs / 86_400)])
    } else {
        format_short_date(ts)
    }
}

/// Display name for AI provider (`Resources.resw: S_ai_provider_*`).
pub fn provider_display_name(provider: &str) -> &str {
    match provider {
        "gemini" => "Google Gemini",
        "openai-compatible" => "OpenAI-compatible",
        "claude" => "Anthropic Claude",
        other => other,
    }
}

/// Map a mock capture title to its demo PNG filename in `assets\demo\index.json`.
pub fn demo_image_filename_for_title(title: &str) -> Option<&'static str> {
    Some(match title {
        "Acme invoice 4471 - Gmail" => "mail-invoice.png",
        "Quarterly planning - Google Docs" => "docs-planning.png",
        "NavigationView class - Microsoft Learn" => "docs-navview.png",
        "Flights Hanoi to Tokyo - Google Flights" => "flights-han-nrt.png",
        "Pull request #12: replay export - GitHub" => "pr-replay-export.png",
        "AgentClient.cs - BetterRecall - Visual Studio Code" => "code-agentclient.png",
        "settings.json - BetterRecall - Visual Studio Code" => "code-settings.png",
        "README.md - notes - Visual Studio Code" => "code-readme.png",
        "Daily standup | Microsoft Teams" => "chat-standup.png",
        "Chat | Design review | Microsoft Teams" => "chat-design-review.png",
        "Downloads - File Explorer" => "explorer-downloads.png",
        "Pictures - File Explorer" => "explorer-pictures.png",
        "Thesis draft v3.docx - Word" => "word-thesis.png",
        "Meeting notes 2026-11.docx - Word" => "word-meeting-notes.png",
        "Budget 2026.xlsx - Excel" => "excel-budget.png",
        "dotnet build - Windows Terminal" => "term-dotnet-build.png",
        "git log - Windows Terminal" => "term-git-log.png",
        "Spotify Premium" => "music-player.png",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_source_text_names_the_app_in_front_only_when_it_differs() {
        assert_eq!("Sound from ms-teams", audio_source_text("ms-teams.exe", ""));
        assert_eq!("Sound from chrome", audio_source_text("chrome.exe", "Chrome.exe"));
        assert_eq!(
            "Sound from chrome while Code was in front",
            audio_source_text("chrome.exe", "Code.exe")
        );
        assert_eq!("", audio_source_text("", "Code.exe"));
    }

    #[test]
    fn index_queue_banner_text_variants() {
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let plain = MockAgent::new(MockOptions::default()).status();
        assert!(!index_queue_banner_visible(&plain));
        assert_eq!("", index_queue_banner_text(&plain));

        let full = MockAgent::new(MockOptions { index_queue: true, ..Default::default() }).status();
        assert!(index_queue_banner_visible(&full));
        let text = index_queue_banner_text(&full);
        assert!(text.starts_with("About 1,840 captures are waiting to be indexed"));
        assert!(text.contains("(about 20 min)"));
        assert!(text.contains("GPU left to blender.exe."));
        assert!(text.ends_with("3 screens were not saved because text could not be checked in time."));

        let mut st = full.clone();
        st.gpu_yield = None;
        st.capture_drops = None;
        if let Some(q) = st.index_queue.as_mut() {
            q.jobs_per_min = None;
        }
        assert_eq!(
            "About 1,840 captures are waiting to be indexed, so new captures take longer to show up in Timeline and Search. To catch up faster, lower the performance setting, capture less often, or raise the screen change threshold.",
            index_queue_banner_text(&st)
        );

        let mut two = full.clone();
        if let Some(g) = two.gpu_yield.as_mut() {
            let extra = g.programs[0].clone();
            g.programs.push(extra);
        }
        assert!(index_queue_banner_text(&two).contains("GPU left to blender.exe and 1 more."));

        let mut short = full.clone();
        if let Some(q) = short.index_queue.as_mut() {
            q.long = false;
        }
        assert!(!index_queue_banner_visible(&short));
        let mut locked = full;
        locked.locked = true;
        assert!(!index_queue_banner_visible(&locked));
    }

    #[test]
    fn hour_label_and_replay_link_parsing() {
        assert_eq!(format_hour_label(0), "12:00 AM");
        assert_eq!(format_hour_label(8), "8:00 AM");
        assert_eq!(format_hour_label(12), "12:00 PM");
        assert_eq!(format_hour_label(23), "11:00 PM");

        assert_eq!(
            parse_replay_link("r_001@45000"),
            Some(("r_001".to_string(), 45_000))
        );
        assert_eq!(parse_replay_link("r_001@-5"), Some(("r_001".to_string(), 0)));
        assert_eq!(parse_replay_link("@100"), None);
        assert_eq!(parse_replay_link("r_001"), None);
    }

    #[test]
    fn status_detail_parts_says_audio_dropped() {
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let mut st = MockAgent::new(MockOptions::default()).status();
        st.audio = AudioState { system: true, ..AudioState::default() };
        assert!(status_detail_parts(&st, 2000.0).iter().any(|p| p == "System audio"));
        st.audio.dropping = true;
        let parts = status_detail_parts(&st, 2000.0);
        assert!(parts.iter().any(|p| p == "Audio: most dropped"));
        assert!(!parts.iter().any(|p| p == "System audio"));
        st.audio.dropping = false;
        st.audio.models_missing = true;
        assert!(status_detail_parts(&st, 2000.0).iter().any(|p| p == "Audio models missing"));
        st.audio.system = false;
        assert!(!status_detail_parts(&st, 2000.0).iter().any(|p| p == "Audio models missing"));
    }

    #[test]
    fn status_detail_parts_shows_no_audio_device() {
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let mut st = MockAgent::new(MockOptions::default()).status();
        st.audio = AudioState::default();
        assert!(!status_detail_parts(&st, 2000.0).iter().any(|p| p == "No audio device"));
        st.audio.no_output_device = true;
        assert!(status_detail_parts(&st, 2000.0).iter().any(|p| p == "No audio device"));
        st.audio = AudioState {
            mic: false,
            no_mic_device: true,
            ..AudioState::default()
        };
        let parts = status_detail_parts(&st, 2000.0);
        assert!(parts.iter().any(|p| p == "No audio device"));
        assert!(!parts.iter().any(|p| p == "Microphone"));
        assert!(!status_detail_parts(&st, 600.0).iter().any(|p| p == "No audio device"));
    }

    #[test]
    fn full_date_time_f_contains_expected_parts() {
        let ts = Utc::now();
        let s = format_full_date_time_f(ts);
        assert!(s.contains(", "));
        assert!(s.ends_with(" AM") || s.ends_with(" PM"));
    }
}

#[cfg(test)]
mod models_missing_tests {
    use super::{ModelComponent, ModelsList};

    fn list(parts: &[(&str, &str)]) -> ModelsList {
        ModelsList {
            models_dir: String::new(),
            repo: String::new(),
            revision: String::new(),
            components: parts
                .iter()
                .map(|(id, state)| ModelComponent {
                    id: id.to_string(),
                    title: String::new(),
                    description: String::new(),
                    sets: Vec::new(),
                    bytes: 0,
                    state: state.to_string(),
                    update_pending: false,
                })
                .collect(),
            full_bytes: 0,
            minimal_bytes: 0,
            lite_bytes: 0,
            free_bytes: 0,
            downloading: false,
            needed: Vec::new(),
        }
    }

    #[test]
    fn search_models_missing_only_when_no_embedder_is_complete() {
        assert!(!list(&[]).search_models_missing(), "not loaded yet");
        assert!(
            list(&[("embeddinggemma-2", "missing"), ("ocr", "complete")]).search_models_missing()
        );
        assert!(list(&[("embeddinggemma-2", "partial")]).search_models_missing());
        assert!(!list(&[("embeddinggemma-2-lite", "complete")]).search_models_missing());
        assert!(!list(&[("embedder", "complete")]).search_models_missing());
    }
}
