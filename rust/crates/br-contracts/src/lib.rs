// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Wire types, pipe framing (line and binary), full settings schema and validation,
//! install/data layout, and Whisper language table shared across BetterRecall crates.

pub mod app_names;
pub mod atomic_file;
pub mod backup;
pub mod bypass;
pub mod cpu_threads;
pub mod crash_trace;
pub mod developer;
pub mod edition;
pub mod embedding_models;
pub mod export_folders;
pub mod framing;
pub mod gate_names;
pub mod gpu_adapters;
pub mod gpu_yield;
pub mod hotkey;
pub mod hw_balance;
pub mod json;
pub mod languages;
pub mod laptop_power;
pub mod layout;
pub mod local_time;
pub mod log;
pub mod logfiles;
pub mod mcp_prompt;
pub mod mcp_tools;
pub mod notices;
pub mod model_check;
pub mod model_files;
pub mod model_pick;
pub mod models;
pub mod ner_models;
pub mod notifications;
pub mod nsfw;
pub mod panic_report;
pub mod ocr_models;
pub mod performance;
pub mod pipe_open;
pub mod placement;
pub mod placement_plan;
pub mod privacy_guard;
pub mod process_args;
pub mod replay_folders;
pub mod run_times;
pub mod settings;
pub mod text;
pub mod usage;
pub mod whisper_languages;
pub mod whisper_models;
pub mod worker_lanes;

pub use cpu_threads::{CPU_THREADS_MAX, CpuThreadsBench, CpuThreadsRun};
pub use edition::{Availability, Edition, Feature, InstallChoice};
pub use framing::{
    BinaryFrame, Envelope, ErrorReply, Frame, FrameError, LineError, LineBuffer,
    LineProtocol, PipeEnvelope,
};
pub use hotkey::Hotkey;
pub use gpu_adapters::{GraphicsCard, graphics_cards, is_discrete_adapter, is_integrated_gpu};
pub use gpu_yield::{
    GPU_YIELD_MODES, GpuProgram, GpuReply, GpuYieldMode, GpuYieldStatus, YieldHold,
};
pub use json::{
    DotNetFormatter, DotNetPrettyFormatter, dotnet_base64, dotnet_float, merge_section,
    parse_jsonc_object, strip_jsonc, to_json_string, to_pretty_json_string, utc_timestamp,
};
pub use laptop_power::{
    LAPTOP_MODES, LaptopMode, PowerPlan, PowerState,
};
pub use model_check::{CHECK_FLAG, CheckCosts, CheckRequest, CheckResult, CheckVerdict, SelfTest};
pub use crash_trace::CrashTrace;
pub use placement::{
    DeviceClass, DeviceId, DeviceTrouble, ModelMove, ModelPlacement, Placement, PlacementReport, RunningModel, Trouble,
};
pub use placement_plan::{PlacementPlan, PlanState, PlannedCheck, PlannedMove, PlannedPlace, PlannedShare, Shortage};
pub use run_times::{
    HardwareRow, HardwareState,
    MeasuredDevice, MeasuredModel, ModelMeasurements, ModelRuns, ModelSetup, RunTimes, RunTotals,
};
pub const PREPARE_MODELS_FLAG: &str = "--prepare-models";

pub use layout::{
    DataPaths, InstallLayout, LEGACY_TPM_KEY_NAME, PipeNames, RELAY_INSTALL_FILE, full_path,
    read_install_record, tpm_key_name_for,
};
pub use local_time::{first_valid_local, local_range_end, local_range_start};
pub use model_files::ModelFileList;
pub use models::BENCH_REMOVED;
pub use models::{
    DROPPED_NOT_LOADED, EmbedWordsReply, KIND_QUERY_IF_LOADED,
    FILTER_MODEL_MISSING, HISTORY_UNREADABLE, PAUSE_HISTORY_NEWER, SEARCH_MODEL_MISSING, SEARCH_MODEL_UNFIT,
    AMD_EP_DOWNLOADED, AMD_EP_DOWNLOADING, AMD_EP_FAILED, AMD_EP_READY, AMD_EP_UNAVAILABLE,
    AMD_EP_UNSUPPORTED, ActiveFallback, WorkerFallbacks, AgentStatus, AiStatus, AmdEpStatus, AiUsage, AudioState, AuditEntry, BenchDevice, BenchReport, BenchResult,
    CaptureBench, CaptureDetail, CaptureDrops, CaptureInfo, INDEX_QUEUE_CLEAR_SECS, INDEX_QUEUE_LONG_COUNT, INDEX_QUEUE_LONG_SECS, IndexQueueStatus, index_queue_long, CaptureKind, CaptureMeta, CaptureRecheck, ChatApprovalItem, ChatDetail, ChatEvent,
    ChatMessage, ChatRecord, ChatSource, ChatStep, ChatSummary, ChatWork, CoreHostOptions, DescribePreview,
    DescribeResult, EmbeddingInfo, EmbeddingSwitchEstimate, EncoderBench, ExportRequest, ExportResult, FacetCount,
    FacetsReply, GpuInfo, HardwareInfo, HistoryEntry, ItemsReply, ModelComponent, ModelsList,
    AgentDownload, ModelsProgress, MonitorInfo, NeededModel, NewAudioCapture, NewReplayFrame, NewScreenCapture,
    NpuInfo, NsfwBenchRow, NsfwEngineStatus, OCR_BENCH_BR, OCR_BENCH_WINDOWS, OcrBenchRow, NerBenchRow, WhisperBenchRow, NsfwScores, OcrEntity, OcrLine, OcrResult, OcrRetry, OsIntegrityFinding, OsIntegrityRow,
    OsIntegrityState, PasswordStatus, PauseSpan, PendingJob, PurgeConfirmReply, PurgeNotice,
    PurgeResult, PurgeScope, PurgedWindowError, QueueState, Recommendation, RecoveryCodeReply,
    RecoveryStatus, ReindexStatus, RemovedEvent, ReplayClip, ReplayTextReason, ReplayTextStatus,
    SearchBench, SearchHit, SearchMode, SearchRequest,
    SearchResponse, REPLAY_PART_BYTES, ReplayPart, StorageUse, StoreStats, ThumbData, TokenBench, TranscribeResult,
    TranscriptSegment, UnlockReply, UpdateOffer, UpdateProgress, UpdateStatus, UrgentUpdate, VersionReply, WorkerHello,
    WorkerRequest, WorkerResponse,
};
pub use ner_models::*;
pub use performance::{
    PerfBudget, PerfContext, PerfMode, ThreadsRule, WhisperRule, WorkerPriority,
};
pub use pipe_open::open_pipe;
pub use privacy_guard::{
    KEY_PROTECTION, LOCAL_CHECKED_MODEL, UNLOCK_METHOD, apply_guarded_key, extract_guarded_values, guarded_key_label,
    guarded_key_names, guarded_keys, key_protection_weaker, restore_weakened_keys, restore_weakened_keys_trusting, weakened_keys,
};
pub use settings::{
    AiDefaults, AiSettings, AiShare, AudioSettings, CaptureSettings, DeveloperSettings,
    AmdMode, GateSettings, GovernanceSettings,
    HotkeySettings, IMAGE_TOKEN_BUDGETS, IMAGE_TOKEN_FALLBACK, IndexSettings, InferenceSettings,
    IpcSettings, KeyframeSettings, LogSettings, McpSettings, OcrSettings, PerformanceSettings, ReadClient,
    PrivacySettings,
    ReplaySettings, RetentionSettings, SecuritySettings, Settings, StorageSettings, UiSettings,
    UpdateSettings, all_hotkeys, format_image_tokens, hotkey_ok, is_abs_path, is_loopback_endpoint, valid_ai_endpoint,
    valid_ai_model, valid_hotkey, valid_ocr_languages, valid_pipe_name, validate_settings,
};
pub use text::strip_suffix_ci;
pub use whisper_languages::WhisperLanguages;
