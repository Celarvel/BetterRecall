// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Data models and formatting helpers ported from `BetterRecall.Contracts` (`Models.cs`) and `BetterRecall.UI.Logic` (`ViewModels.cs`).

#![allow(dead_code)]

use crate::i18n::{tr, trf};
use chrono::{DateTime, Local, Timelike, Utc};
use serde::{Deserialize, Serialize};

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
    let src = br_contracts::app_names::label(app);
    let fg = br_contracts::app_names::label(fg_app);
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
    pub redaction: br_contracts::mcp_prompt::RedactionLevel,
    pub capture_id: String,
    pub capture_title: String,
    pub capture_app: String,
    pub bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct DescribeResult {
    pub text: String,
    pub provider: String,
    pub model: String,
    pub took_ms: u64,
}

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
                    .map(br_contracts::local_range_start)
                    .unwrap_or_else(|| now - chrono::Duration::hours(24));
                (Some(midnight), None)
            }
            Self::Last7Days => (Some(now - chrono::Duration::days(7)), None),
            Self::Last30Days => (Some(now - chrono::Duration::days(30)), None),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindFilter {
    All,
    Screen,
    Audio,
}

impl KindFilter {
    const ALL: [Self; 3] = [Self::All, Self::Screen, Self::Audio];

    pub fn offered(hears: bool) -> &'static [Self] {
        if hears { &Self::ALL } else { &Self::ALL[..2] }
    }

    pub fn label(self, hears: bool) -> &'static str {
        match self {
            Self::All if !hears => tr("All types"),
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

    pub fn header(self, image_search: bool) -> &'static str {
        match self {
            Self::Text => tr("Text matches"),
            Self::Visual if !image_search => tr("Matches by meaning"),
            Self::Visual => tr("Visual matches"),
            Self::Audio => tr("Audio matches"),
            Self::Replay => tr("Replay matches"),
        }
    }
}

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

    pub fn name_lines(&self) -> String {
        const MAX_TITLE: usize = 120;
        let full = self.display_title().split_whitespace().collect::<Vec<_>>().join(" ");
        let mut name: String = full.chars().take(MAX_TITLE).collect();
        if name.len() < full.len() {
            name.push('…');
        }
        let when = format_date_time_upper_g(self.ts);
        let app = br_contracts::app_names::label(&self.app);
        let below = if self.title.trim().is_empty() || app.is_empty() {
            when
        } else {
            format!("{app} · {when}")
        };
        if name.is_empty() { below } else { format!("{name}\n{below}") }
    }

    pub fn badge_text(&self) -> &str {
        if !self.site.is_empty() {
            &self.site
        } else {
            br_contracts::app_names::label(&self.app)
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
    pub no_output_device: bool,
    pub no_mic_device: bool,
    pub dropping: bool,
    pub models_missing: bool,
}

impl AudioState {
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
pub use br_contracts::settings::{AiSettings, McpSettings, Settings};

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
    pub pause_detail: Option<String>,
    pub wrong_account: bool,
    pub developer_mode_used: bool,
    pub reindex: Option<ReindexStatus>,
    pub gpu_yield: Option<br_contracts::GpuYieldStatus>,
    pub capture_drops: Option<br_contracts::CaptureDrops>,
    pub replay_text: Option<br_contracts::ReplayTextStatus>,
    pub index_queue: Option<br_contracts::IndexQueueStatus>,
    pub nsfw_engine: Option<br_contracts::NsfwEngineStatus>,
    pub amd_ep: Option<br_contracts::AmdEpStatus>,
    pub fallbacks: Vec<br_contracts::ActiveFallback>,
    pub excluded_visible: bool,
    pub bypass: Vec<br_contracts::bypass::BypassActive>,
    pub bypass_programs: Vec<br_contracts::bypass::ProgramBypass>,
    pub update_offer: Option<br_contracts::UpdateOffer>,
    pub exits: AgentExits,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentExits {
    pub gate_programs: bool,
    pub gate_program_ran: bool,
    pub network_folder: Option<&'static str>,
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

#[derive(Default)]
struct QueueBannerClosed(bool);

impl gpui::Global for QueueBannerClosed {}

pub fn close_index_queue_banner(cx: &mut gpui::App) {
    cx.set_global(QueueBannerClosed(true));
    cx.refresh_windows();
}

pub fn index_queue_banner_open(st: &AgentStatus, cx: &mut gpui::App) -> bool {
    if !st.locked && st.index_queue.as_ref().is_some_and(|q| !q.long) {
        cx.set_global(QueueBannerClosed(false));
    }
    index_queue_banner_visible(st) && !cx.try_global::<QueueBannerClosed>().is_some_and(|c| c.0)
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalAiModel {
    pub id: String,
    pub vision: bool,
    pub leaves_pc: bool,
    pub runs_here: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalAiProbe {
    pub endpoint: String,
    pub api: String,
    pub server: String,
    pub version: String,
    pub models: Vec<LocalAiModel>,
}

impl LocalAiProbe {
    pub fn listed(&self, model: &str) -> Option<&LocalAiModel> {
        let ids = self.models.iter().map(|m| m.id.as_str());
        br_contracts::AiDefaults::listed_model(&self.server, ids, model).map(|i| &self.models[i])
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalAiFound {
    pub port: u16,
    pub preset: String,
    pub found: bool,
    pub probe: Option<LocalAiProbe>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleAssistPreview {
    pub provider: String,
    pub system: String,
    pub docs_version: String,
    pub rule: String,
    pub redacted: usize,
    pub user_folder_hidden: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleAssistAnswer {
    pub text: String,
    pub dropped: Vec<usize>,
    pub invented: Vec<usize>,
    pub question: bool,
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
    pub num: Option<i32>,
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
    pub work: br_contracts::ChatWork,
}

#[derive(Debug, Clone)]
pub struct ChatDetail {
    pub chat: ChatSummary,
    pub messages: Vec<ChatMessage>,
    pub approved: bool,
    pub shared: Option<String>,
    pub bypass: bool,
}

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
    pub adapter: Option<String>,
    pub mem_mb: Option<f64>,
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
    pub ocr: Vec<br_contracts::OcrBenchRow>,
    pub whisper: Vec<br_contracts::WhisperBenchRow>,
    pub ner: Vec<br_contracts::NerBenchRow>,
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
    pub replay_skipped: bool,
    pub capture: Option<CaptureBench>,
    pub search: Option<SearchBench>,
    pub recommendations: Vec<Recommendation>,
    pub undo: Option<serde_json::Value>,
}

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
    pub variant_bytes: i64,
    pub free_bytes: i64,
    pub downloading: bool,
    pub needed: Vec<NeededModel>,
    pub waits_for_unmetered: Vec<String>,
    pub agent_download: Option<AgentDownload>,
}

#[derive(Debug, Clone)]
pub struct AgentDownload {
    pub target: String,
    pub progress: br_contracts::ModelsProgress,
}

#[derive(Debug, Clone)]
pub struct NeededModel {
    pub id: String,
    pub title: String,
    pub bytes: i64,
    pub later: bool,
}

impl ModelsList {
    pub fn needed_reason(&self) -> &'static str {
        if self.needed.iter().all(|n| n.later) {
            "{0}. You chose to install them later."
        } else if self.needed.iter().any(|n| n.later) {
            "{0}. BetterRecall needs them now."
        } else {
            "{0}. Left out because this PC did not use them; BetterRecall needs them now."
        }
    }

    pub fn needed_text(&self) -> Option<String> {
        if self.needed.is_empty() {
            return None;
        }
        let names: Vec<&str> = self.needed.iter().map(|n| n.title.as_str()).collect();
        let bytes: i64 = self.needed.iter().map(|n| n.bytes).sum();
        Some(format!("{}, {}", names.join(", "), crate::views::settings_schema::format_decimal_size(bytes)))
    }

    pub fn search_models_missing(&self) -> bool {
        !self.components.is_empty()
            && !self.components.iter().any(|c| {
                (c.id == "embedder" || c.id.starts_with("embeddinggemma")) && c.state == "complete"
            })
    }
}

pub fn search_model_notice(list: &ModelsList, st: &AgentStatus) -> Option<(&'static str, &'static str)> {
    let told = |code: &str| st.warnings.iter().any(|w| w == code);
    if told(br_contracts::SEARCH_MODEL_UNFIT) {
        return Some((SEARCH_MODEL_UNFIT_TITLE, SEARCH_MODEL_UNFIT_TEXT));
    }
    (list.search_models_missing() || told(br_contracts::SEARCH_MODEL_MISSING))
        .then_some((SEARCH_MODELS_MISSING_TITLE, SEARCH_MODELS_MISSING_TEXT))
}

pub const SEARCH_MODEL_UNFIT_TITLE: &str = "The installed search model does not fit";
pub const SEARCH_MODEL_UNFIT_TEXT: &str = "It belongs to another version of BetterRecall. New screens do not show in Timeline and Search until the right model is installed. Until then, search finds older captures by their words only. Download the model in Settings > Inference & Performance > Models.";

pub const SEARCH_MODELS_MISSING_TITLE: &str = "Search models are not installed";
pub const SEARCH_MODELS_MISSING_TEXT: &str = "New screens do not show in Timeline and Search until the models are installed. Until then, search finds older captures by their words only. Download the models in Settings > Inference & Performance > Models.";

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
    pub waits_for_unmetered: bool,
    pub metered_download: bool,
    pub model_bytes: Option<i64>,
    pub last_result: Option<br_contracts::models::LastUpdate>,
}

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

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpStandingApproval {
    pub client: String,
    pub display: String,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpTemporaryApproval {
    pub id: String,
    pub client: String,
    pub display: String,
    pub tool: String,
    pub minutes_left: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReadAccessRow {
    pub id: String,
    pub name: String,
    pub minutes_left: i64,
    pub mcp: bool,
    pub can_block: bool,
    pub can_allow: bool,
    pub held: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BlockedProcess {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReadAccessState {
    pub allowed: Vec<br_contracts::settings::ReadClient>,
    pub blocked: Vec<br_contracts::settings::ReadClient>,
    pub blocked_now: Vec<BlockedProcess>,
    pub temporary: Vec<ReadAccessRow>,
    pub denied: Vec<ReadAccessRow>,
    pub waiting: Vec<ReadAccessRow>,
    pub paused_minutes: i64,
    pub held_more: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadAccessChange {
    Allow,
    Remove,
    End,
    Block,
    Unblock,
}

impl ReadAccessChange {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Remove => "remove",
            Self::End => "end",
            Self::Block => "block",
            Self::Unblock => "unblock",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalApiState {
    pub token_set: bool,
    pub listening: bool,
    pub port: u16,
    pub token: Option<String>,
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

pub fn format_int_commas(n: i64) -> String {
    crate::i18n::group_int(n)
}

pub fn format_short_date(ts: DateTime<Utc>) -> String {
    crate::i18n::local_short_date(ts)
}

pub fn format_short_naive_date(d: chrono::NaiveDate) -> String {
    crate::i18n::short_date(d)
}

pub fn format_full_date_time_f(ts: DateTime<Utc>) -> String {
    crate::i18n::local_full_date_time(ts)
}

pub fn format_hour_label(hour: u32) -> String {
    crate::i18n::short_time(hour % 24, 0)
}

pub fn parse_replay_link(param: &str) -> Option<(String, i32)> {
    let idx = param.rfind('@')?;
    if idx == 0 {
        return None;
    }
    let id = param[..idx].to_string();
    let ms = param[idx + 1..].parse::<i32>().ok()?.max(0);
    Some((id, ms))
}

pub fn format_short_time(ts: DateTime<Utc>) -> String {
    crate::i18n::local_short_time(ts)
}

pub fn pause_reason_text(reason: Option<&str>) -> &'static str {
    match reason.unwrap_or("user") {
        "battery" => tr("on battery"),
        "consent" => tr("waiting for your consent"),
        "denylist" => tr("private window"),
        "fullscreen" => tr("full-screen app"),
        "bench" => tr("testing this PC"),
        "restore" => tr("until you close the message about the restore"),
        "ipc" => tr("by a script"),
        "mcp" => tr("by an AI app"),
        "keylocked" => tr("waiting for passphrase"),
        "storeerror" => tr("storage could not be opened, retrying"),
        br_contracts::PAUSE_HISTORY_NEWER => tr("this history needs a newer version of BetterRecall"),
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
    } else if device.eq_ignore_ascii_case("starting") {
        tr("Starting AI models")
    } else {
        device
    }
}

pub fn is_user_paused(st: &AgentStatus) -> bool {
    st.user_paused
        || (st.paused && matches!(st.pause_reason.as_deref(), Some("user" | "ipc" | "mcp")))
}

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

pub fn drops_without_text(st: &AgentStatus) -> bool {
    st.capturing
        && st
            .warnings
            .iter()
            .any(|w| matches!(w.as_str(), "ocr-missing" | "ocr-windows-language" | "ocr-failing-dropping"))
}

pub fn is_drive_nearly_full(st: &AgentStatus) -> bool {
    st.paused
        && st.pause_reason.as_deref() == Some("storage")
        && matches!(
            st.pause_detail.as_deref(),
            Some(br_contracts::StorageSettings::FLOOR_PAUSE_DETAIL | br_contracts::StorageSettings::FLOOR_OVERWRITE_DETAIL)
        )
}

pub fn storage_bar_texts(st: &AgentStatus) -> (&'static str, &'static str) {
    if is_drive_nearly_full(st) && st.pause_detail.as_deref() == Some(br_contracts::StorageSettings::FLOOR_OVERWRITE_DETAIL) {
        (
            tr("Capture is paused: drive nearly full"),
            tr("Overwrite oldest is on, but deleting old captures does not free enough space. Free up space on the data drive."),
        )
    } else if is_drive_nearly_full(st) {
        (
            tr("Capture is paused: drive nearly full"),
            tr("The free space check is off, but the data drive is nearly full. Capture resumes when 200 MB are free."),
        )
    } else {
        (
            tr("Capture is paused: storage limit"),
            tr("Free up space on the data drive, raise the maximum size, or turn on Overwrite oldest."),
        )
    }
}

pub fn status_state_parts(st: &AgentStatus, now: DateTime<Utc>) -> Vec<String> {
    let mut parts = Vec::with_capacity(2);
    if st.paused {
        let reason = if is_drive_nearly_full(st) {
            tr("drive nearly full")
        } else if st.pause_detail.as_deref() == Some(br_contracts::HISTORY_UNREADABLE) {
            tr("this history is damaged")
        } else {
            pause_reason_text(st.pause_reason.as_deref())
        };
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
        parts.push(if st.capturing && st.excluded_visible {
            tr("Not saving: an excluded window is visible").to_string()
        } else if drops_without_text(st) {
            tr("Not saving: text recognition is not working").to_string()
        } else if st.capturing {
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

pub fn status_detail_parts(st: &AgentStatus, window_width: f32) -> Vec<String> {
    let mut parts = Vec::new();
    if window_width >= 700.0 && st.audio.dropping {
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
            &[&format_int_commas(st.store.rows), &crate::views::settings_schema::format_size(st.store.bytes)],
        ));
    }
    parts
}

pub fn status_full_parts(st: &AgentStatus, now: DateTime<Utc>) -> Vec<String> {
    let mut parts = status_state_parts(st, now);
    parts.extend(status_detail_parts(st, 2000.0));
    parts
}

pub fn app_name(app: &str) -> &str {
    br_contracts::app_names::stem(app)
}

pub fn format_date_time_g(ts: DateTime<Utc>) -> String {
    crate::i18n::local_short_date_time(ts)
}

pub fn format_date_time_upper_g(ts: DateTime<Utc>) -> String {
    let local = ts.with_timezone(&Local);
    format!(
        "{} {}",
        crate::i18n::short_date(local.date_naive()),
        crate::i18n::long_time(local.hour(), local.minute(), local.second())
    )
}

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

pub const GATE_MAX_ENCODED_BYTES: usize = 60 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateRuleInfo {
    pub name: String,
    pub enabled: bool,
    pub trigger: String,
    #[serde(default)]
    pub last_run: Option<i64>,
    #[serde(default)]
    pub last_result: Option<String>,
    #[serde(default)]
    pub running: u32,
    #[serde(default)]
    pub locked_run: bool,
    #[serde(default = "default_true")]
    pub while_locked: bool,
    #[serde(default = "default_true")]
    pub while_locked_default: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateStatusInfo {
    #[serde(default)]
    pub rules: u32,
    #[serde(default)]
    pub enabled: u32,
    #[serde(default)]
    pub running: u32,
    #[serde(default)]
    pub paused: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateRejectedFile {
    pub name: String,
    #[serde(default)]
    pub time: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateListReply {
    #[serde(default)]
    pub rules: Vec<GateRuleInfo>,
    #[serde(default)]
    pub status: Option<GateStatusInfo>,
    #[serde(default)]
    pub rejected: Vec<GateRejectedFile>,
    #[serde(default)]
    pub powerful: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateRunStep {
    pub step: String,
    pub result: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateRunRecord {
    pub run_id: u64,
    pub rule: String,
    pub start: i64,
    pub end: i64,
    pub result: String,
    #[serde(default)]
    pub dry: bool,
    #[serde(default)]
    pub trigger: String,
    #[serde(default)]
    pub steps: Vec<GateRunStep>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateRejectedFirst {
    pub name: String,
    pub toml: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateRejectedReply {
    #[serde(default)]
    pub files: Vec<GateRejectedFile>,
    #[serde(default)]
    pub first: Option<GateRejectedFirst>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateEditBeginReply {
    pub nonce: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateCallerPrompt {
    pub id: String,
    pub display: String,
    #[serde(default)]
    pub script_host: bool,
    #[serde(default)]
    pub can_pin: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateOutsideCall {
    pub ts: String,
    pub caller: String,
    pub verb: String,
    pub result: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateCallersReply {
    #[serde(default)]
    pub pending: Vec<GateCallerPrompt>,
    #[serde(default)]
    pub recent: Vec<GateOutsideCall>,
    #[serde(default)]
    pub pinned: Vec<String>,
    #[serde(default)]
    pub blocked: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateCallerAnswer {
    Allow,
    AllowOnce,
    Deny,
    Never,
}

impl GateCallerAnswer {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::AllowOnce => "once",
            Self::Deny => "deny",
            Self::Never => "never",
        }
    }
}

pub fn gate_caller_key_label(key: &str) -> String {
    let short = |hex: &str| hex.chars().take(12).collect::<String>();
    if let Some(rest) = key.strip_prefix("signer:") {
        let (signer, file) = rest.split_once('|').unwrap_or((rest, ""));
        if file.is_empty() {
            return crate::i18n::trf("Signed by {0}", &[&signer]);
        }
        return crate::i18n::trf("{0}, signed by {1}", &[&file, &signer]);
    }
    if let Some(hex) = key.strip_prefix("sha256:") {
        return crate::i18n::trf("Unsigned program, SHA-256 {0}…", &[&short(hex)]);
    }
    if let Some(hex) = key.strip_prefix("script:") {
        return crate::i18n::trf("Script, fingerprint {0}…", &[&short(hex)]);
    }
    key.to_string()
}

pub fn gate_outside_result_label(result: &str) -> &'static str {
    match result {
        "ok" => crate::i18n::tr("Allowed"),
        "failed" => crate::i18n::tr("Failed"),
        "blocked" => crate::i18n::tr("Blocked"),
        "unidentified" => crate::i18n::tr("Not identified, refused"),
        "asked" => crate::i18n::tr("Refused, asked you"),
        _ => crate::i18n::tr("Refused"),
    }
}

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

pub fn ai_ends_guarantee(a: &AiSettings) -> bool {
    a.enabled && a.provider != "local"
}

pub fn local_ai_in_cloud(a: &AiSettings) -> bool {
    a.enabled && a.provider == "local" && br_contracts::AiDefaults::leaves_pc(a)
}

pub fn provider_display_name(provider: &str) -> &str {
    match provider {
        "gemini" => "Google Gemini",
        "openai-compatible" => "OpenAI-compatible",
        "claude" => "Anthropic Claude",
        "local" => crate::i18n::tr("Local AI"),
        other => other,
    }
}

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
    fn app_name_strips_exe_and_keeps_multibyte_names_whole() {
        let _why = br_testwhy::why!("dabd578: app_name sliced app[len-4..] and crashed the UI window on non-ASCII app names ending in multi-byte UTF-8");
        assert_eq!(app_name("chrome.exe"), "chrome");
        assert_eq!(app_name("Code.EXE"), "Code");
        assert_eq!(app_name("Cốc Cốc"), "Cốc Cốc");
        assert_eq!(app_name("Trình duyệt Cốc Cốc.exe"), "Trình duyệt Cốc Cốc");
        assert_eq!(app_name("日本語"), "日本語");
        assert_eq!(app_name("ệ"), "ệ");
        assert_eq!(app_name(".exe"), "");
        assert_eq!(app_name(""), "");
    }

    #[test]
    fn worker_starting_shows_as_starting_ai_models() {
        let _why = br_testwhy::why!("394bb2d: status bar showed Not loaded while worker booted; device starting must display Starting AI models (agents.md 3.6, 5)");
        assert_eq!(device_display_text("starting"), "Starting AI models");
        assert_eq!(device_display_text("none"), "Not loaded");
        assert_eq!(device_display_text("GPU"), "GPU");
    }

    #[test]
    fn status_tells_that_an_excluded_window_stops_saving() {
        let _why = br_testwhy::why!("Optiplex 2026-12-23: Home said Capturing while a visible excluded window kept every screen out of the history");
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let mut st = MockAgent::new(MockOptions::default()).status();
        st.paused = false;
        st.capturing = true;
        let first = |st: &AgentStatus| status_state_parts(st, Utc::now()).remove(0);
        assert_eq!("Capturing", first(&st));
        st.excluded_visible = true;
        assert_eq!("Not saving: an excluded window is visible", first(&st));
        st.capturing = false;
        assert_eq!("Not capturing", first(&st));
    }

    #[test]
    fn a_nearly_full_drive_is_not_called_a_storage_limit() {
        let _why = br_testwhy::why!("Optiplex full drive 2026-12-24: the pause below 100 MB with the free space check off needs its own banner and status text; the storage limit text asks for a larger maximum size, which does not help");
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let mut st = MockAgent::new(MockOptions::default()).status();
        st.paused = true;
        st.paused_until = None;
        st.pause_reason = Some("storage".to_string());
        st.pause_detail = None;
        assert_eq!("Paused: storage limit", status_state_parts(&st, Utc::now())[0]);
        assert_eq!("Capture is paused: storage limit", storage_bar_texts(&st).0);
        st.pause_detail = Some("drive-nearly-full".to_string());
        assert_eq!("Paused: drive nearly full", status_state_parts(&st, Utc::now())[0]);
        let (title, text) = storage_bar_texts(&st);
        assert_eq!("Capture is paused: drive nearly full", title);
        assert!(text.contains(&format!("{} MB", br_contracts::StorageSettings::FLOOR_RESUME_MB)));
        st.pause_detail = Some("drive-nearly-full-overwrite".to_string());
        assert_eq!("Paused: drive nearly full", status_state_parts(&st, Utc::now())[0]);
        assert!(!storage_bar_texts(&st).1.contains("turn on"), "it is on already");
        let setting = crate::views::settings_schema::ALL_SETTINGS.iter().find(|s| s.key == "storage.minFreeGb").unwrap();
        assert!(setting.description.unwrap().contains(&format!("below {} MB", br_contracts::StorageSettings::FLOOR_MB)));
    }

    #[test]
    fn status_tells_that_missing_text_recognition_stops_saving() {
        let _why = br_testwhy::why!("B17, Optiplex 2026-12-23: the status bar said Capturing while every new screen was dropped because text recognition was missing");
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let mut st = MockAgent::new(MockOptions::default()).status();
        st.paused = false;
        st.capturing = true;
        for code in ["ocr-missing", "ocr-windows-language", "ocr-failing-dropping"] {
            st.warnings = vec![code.to_string()];
            assert_eq!("Not saving: text recognition is not working", status_state_parts(&st, Utc::now())[0]);
        }
        st.warnings = vec!["ocr-missing-saving".to_string(), "ocr-failing".to_string()];
        assert_eq!("Capturing", status_state_parts(&st, Utc::now())[0]);
    }

    #[test]
    fn index_queue_banner_text_variants() {
        let _why = br_testwhy::why!("documented: long index queue banner reports pending counts and GPU yield only while unlocked, hiding counts when locked (agents.md 2.2, 3.6)");
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let plain = MockAgent::new(MockOptions::default()).status();
        assert!(!index_queue_banner_visible(&plain));
        assert_eq!("", index_queue_banner_text(&plain));

        let full = MockAgent::new(MockOptions { index_queue: true, ..Default::default() }).status();
        assert!(index_queue_banner_visible(&full));
        let text = index_queue_banner_text(&full);
        assert!(text.starts_with("About 1,840 captures are waiting in line to be indexed"));
        assert!(text.contains("(about 20 min)"));
        assert!(text.contains("BetterRecall leaves the GPU to blender.exe."));
        assert!(text.ends_with("3 screens were not saved because their text could not be checked in time."));

        let mut st = full.clone();
        st.gpu_yield = None;
        st.capture_drops = None;
        if let Some(q) = st.index_queue.as_mut() {
            q.jobs_per_min = None;
        }
        assert_eq!(
            "About 1,840 captures are waiting in line to be indexed, so new ones take longer to show up in Timeline and Search. To catch up faster, lower the performance setting, capture less often, or raise the screen change threshold.",
            index_queue_banner_text(&st)
        );

        let mut two = full.clone();
        if let Some(g) = two.gpu_yield.as_mut() {
            let extra = g.programs[0].clone();
            g.programs.push(extra);
        }
        assert!(index_queue_banner_text(&two).contains("BetterRecall leaves the GPU to blender.exe and 1 more."));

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
        let _why = br_testwhy::why!("documented: replays:<id>@<ms> link format parses clip ID and non-negative millisecond offset and rejects malformed links (agents.md 3.12)");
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
            variant_bytes: 0,
            free_bytes: 0,
            downloading: false,
            needed: Vec::new(),
            waits_for_unmetered: Vec::new(),
            agent_download: None,
        }
    }

    #[test]
    fn search_models_missing_only_when_no_embedder_is_complete() {
        let _why = br_testwhy::why!("12c6607: Timeline and Search must report missing search models only after list loads and no embedder component is complete (agents.md 3.12)");
        assert!(!list(&[]).search_models_missing(), "not loaded yet");
        assert!(
            list(&[("embeddinggemma-2", "missing"), ("ocr", "complete")]).search_models_missing()
        );
        assert!(list(&[("embeddinggemma-2", "partial")]).search_models_missing());
        assert!(!list(&[("embeddinggemma-2-lite", "complete")]).search_models_missing());
        assert!(!list(&[("embedder", "complete")]).search_models_missing());
    }

    #[test]
    fn a_missing_search_model_in_use_is_told_although_another_is_installed() {
        let _why = br_testwhy::why!("R5 capture 5: with another search model installed the window said nothing while new screens waited for the missing one; the agent now reports that indexing waits for a model");
        let other = list(&[("embeddinggemma-2", "missing"), ("embeddinggemma-2-lite", "complete")]);
        use crate::mock::{AgentApi, MockAgent, MockOptions, SEARCH_MODELS_MISSING_TITLE, SEARCH_MODEL_UNFIT_TITLE, search_model_notice};
        let mut st = MockAgent::new(MockOptions::default()).status();
        assert!(search_model_notice(&other, &st).is_none());
        st.warnings = vec![br_contracts::SEARCH_MODEL_MISSING.to_string()];
        assert_eq!(Some(SEARCH_MODELS_MISSING_TITLE), search_model_notice(&other, &st).map(|n| n.0));
        st.warnings = vec![br_contracts::SEARCH_MODEL_UNFIT.to_string()];
        assert_eq!(Some(SEARCH_MODEL_UNFIT_TITLE), search_model_notice(&other, &st).map(|n| n.0), "installed, but of another index version");
    }
}
