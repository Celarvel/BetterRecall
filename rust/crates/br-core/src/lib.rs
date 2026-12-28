// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! BetterRecall Core library (stages A1 + A2 + A3: settings, logging, CoreJson, crypto,
//! hand-written SQLite3MC binding, encrypted store, vector index, export journal/exporter,
//! recommender, overlapped Win32 named pipes, command processor, CoreHost, and cloud AI).
#![allow(clippy::missing_safety_doc)]

pub mod ai;
pub mod atomic_file;
pub mod backup;
pub mod bypass;
pub mod bypass_ends;
pub mod program_bypass;
pub mod cancel;
pub mod core_host;
pub mod core_json;
pub mod crypto;
mod dpapi_file;
pub mod gate_guard;
pub mod icon_dot;
pub mod install_integrity;
pub mod integration_secrets;
pub mod ipc;
pub mod log_export;
pub mod native_dll;
pub mod privacy_log;
pub mod recommender;
pub mod release_notes;
pub mod retention_memory;
pub mod settings_guard;
pub mod settings_store;
pub mod sqlite;
pub mod store;
pub mod text_redaction;
pub mod traits;
pub mod win32;

pub use ai::{
    AiBudget, ApiKeyStore, AuditFn, BasicTextRedactor, ChatDeps, ChatFailure, ChatFailureError,
    ChatProvider, ChatProviders, ChatRequest, ChatService, ChatShareGate, ClaudeChat,
    CloudDescriber, DescribeError, DescribeRedactor, GeminiChat, HttpRequest, HttpResponse,
    HttpTransport, OpenAiChat, OutgoingImage, ParsedErrorBody, PassThroughRedactor,
    ProviderErrors, ProviderFactoryFn, ProviderHttp, ProviderStreamError, ProviderTurn,
    ShareGateInput, SharePlan, SharedHit, SseReadError, SseReader, TextRedactor, ToolCall,
    ToolOutput, ToolSpec, TransportError, UreqTransport,
};
pub use cancel::{CancelReg, CancelSource, CancelToken, ListenerGuard};
pub use zeroize::Zeroizing;
pub use core_host::CoreHost;
pub use core_json::{
    CaptureEvent, CoreJson, ExportEntry, HelpData, PongData, SubscribedCaptures, SubscribedStatus,
};
pub use crypto::{
    BlobCipher, BlobReader, BlobWriter, CryptoError, DpapiProvider, HelloInterop, HelloProvider,
    HelloVerifyResult, KeyVault, PasswordCheck, SecureKey, TpmProvider, UnlockPassword,
    Win32DpapiProvider, Win32HelloProvider, Win32TpmProvider,
};
pub use gate_guard::{
    ERR_RULES_CHANGED, GATE_GUARD_KEY_LABEL, GATE_GUARD_META_KEY, GATE_RULES_META_KEY, GateGuard,
    GateStartOutcome, rules_hash,
};
pub use ipc::{
    AgentPresence, AuditThrottle, CliPurge, CliPurgeOptions, ClientSession, ClientsChangedFn,
    CommandDeps, CommandProcessor, ConnectedChangedFn, ConnectionHandlerFn, ImageAllowedFn,
    PeerInfo, PipeClient, PipeConnectResult, PipeConnection, PipeKind, PipeLineReader, PipeManager,
    PipeNameFn, PipeServer, PipeStream, ProcessInfo, RejectHandlerFn, Reply, StepClock,
    StoreGetterFn, StreamProducer, Subscription,
};
pub use br_contracts::log::{self, Log, LogLevel, LogSink};
pub use privacy_log::{PrivacyLogError, append as append_privacy_log, verify_chain as verify_privacy_log_chain};
pub use recommender::{EncoderProbe, RecLimits, Recommender};
pub use settings_guard::{GUARD_KEY_LABEL, GUARD_META_KEY, GuardCheckOutcome, SettingsGuard};
pub use settings_store::SettingsStore;
pub use sqlite::{Connection, SqliteError, Statement, Transaction, Value};
pub use store::{
    BinaryVectorIndex, CaptureExporter, EncryptedStore, ExportJournal, GATE_VARS_META_KEY, Ids, RedactedPicture, StaleOcrRow,
    StoreError, VectorCandidate, VectorFilter, VectorIndex,
};
pub use traits::{
    AgentControl, AgentError, EmbedError, ERR_GATE_PRESENCE, GateCall, GateSource, QueryEmbedder, Thumbnailer,
};
