// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Command processor for the UI, public IPC, and MCP pipes (`CommandProcessor.cs` + `CommandProcessor.Chat.cs`).

mod ai;
mod deleting;
mod gate;
mod presence;
mod reading;
mod settings;
mod tasks;
mod unlocking;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::bypass::{
    BYPASS_FOREVER, BYPASS_KEY, BYPASS_LONG_FROM_MINUTES, BYPASS_MINUTES, BypassFeature,
    BypassRequest, BypassState, UNTIL_OFF, bypass_ids, bypass_is_long, bypass_minutes_ok,
    parse_bypass_features,
};
use br_contracts::edition::{Edition, InstallChoice, install_choice};
use br_contracts::mcp_prompt::RedactionLevel;
use br_contracts::gate_names::{GATE_RULE_NAME_ERROR, gate_rule_and_payload, gate_rule_arg};
use br_contracts::{
    AgentStatus, AiDefaults, AiStatus, AuditEntry, BenchReport, CaptureDetail, CaptureKind,
    CaptureMeta, ChatDetail, ChatEvent as WireChatEvent, ChatSummary, DataPaths, DescribePreview,
    Envelope, ExportRequest, FacetsReply, GpuReply, HistoryEntry, ItemsReply, LineError, LineProtocol,
    ModelsProgress, PurgeConfirmReply, PurgeNotice, PurgeResult, PurgeScope, QueueState,
    RecoveryCodeReply, RecoveryStatus, RemovedEvent, ReplayClip, SearchBench, SearchMode,
    SearchRequest, SearchResponse, Settings, StoreStats, UnlockReply, UpdateProgress, VersionReply,
    is_abs_path, utc_timestamp,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::ai::{
    AiBudget, ApiKeyStore, AuditFn, ChatDeps, ChatService, CloudDescriber, DescribeError,
    DescribeRedactor, OutgoingImage, PassThroughRedactor, ProviderFactoryFn, ProviderHttp,
};
use crate::bypass::BypassToken;
use crate::cancel::{CancelSource, CancelToken, ListenerGuard};
use crate::core_host::read_bench_report;
use crate::core_json::{
    CaptureEvent, CoreJson, HelpData, PongData, SubscribedCaptures, SubscribedStatus,
};
use crate::crypto::{BlobCipher, CryptoError, HelloVerifyResult, KeyVault, PasswordCheck, UnlockPassword};
use crate::ipc::audit_throttle::AuditThrottle;
use crate::ipc::gate_callers::{
    AnswerEffect, CallerAnswer, CallerVerdict, GateCallers, OutsideCall, OutsideCaller, signer_label,
};
use crate::ipc::local_api_token::LocalApiShared;
use crate::ipc::mcp_gate::{McpClientInfo, McpGate};
use crate::ipc::pipe_server::{PipeConnection, PipeKind};
use crate::ipc::pipe_stream::{PipeLineReader, PipeStream};
use crate::ipc::read_access::{ReadAccess, ReadSubject};
use crate::program_bypass::{AskKind, ProgramId};
use crate::log::Log;
use crate::recommender::Recommender;
use crate::settings_guard::hex_lower;
use crate::settings_store::SettingsStore;
use crate::store::{CaptureExporter, EncryptedStore, StoreError};
use crate::traits::{
    AgentControl, AgentError, EmbedError, ERR_GATE_PRESENCE, GateCall, GateSource, QueryEmbedder, Thumbnailer,
};
use crate::text_redaction::RedactionOptions;
use crate::win32;

type PendingRead = (PipeLineReader, Result<Option<String>, LineError>);

pub const BYPASS_REPLACED: &str = "bypass-replaced";

struct UiBusyGuard<'a>(&'a dyn AgentControl);

impl<'a> UiBusyGuard<'a> {
    fn new(agent: &'a dyn AgentControl) -> Self {
        agent.ui_busy(true);
        Self(agent)
    }
}

impl Drop for UiBusyGuard<'_> {
    fn drop(&mut self) {
        self.0.ui_busy(false);
    }
}

struct UiStreamGuard<'a> {
    count: &'a AtomicUsize,
    agent: &'a dyn AgentControl,
}

impl<'a> UiStreamGuard<'a> {
    fn new(count: &'a AtomicUsize, agent: &'a dyn AgentControl) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self { count, agent }
    }
}

impl Drop for UiStreamGuard<'_> {
    fn drop(&mut self) {
        if self.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            Log::info("last BetterRecall window connection closed: UI treated as background");
            self.agent.ui_presence("background");
        }
    }
}

struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[derive(Clone, Default)]
struct GateSubCaller {
    key: Option<String>,
    was_pinned: bool,
    by_bypass: bool,
    who: Option<ProgramId>,
}

pub struct ClientSession {
    pub kind: PipeKind,
    pub pid: i32,
    pub image: String,
    purge_tokens: HashMap<String, PurgeTicket>,
    pub(crate) mcp_claim: Option<String>,
    pub(crate) mcp_client: Option<McpClientInfo>,
    pub(crate) created: Option<u64>,
    id: u64,
    pub(crate) peer: Option<PipeStream>,
    relock_ok: bool,
    own_rule: bool,
    pub(crate) http: bool,
    gate_sub_caller: Option<GateSubCaller>,
    gate_locks: u64,
    internal: bool,
    read_sub: Option<ReadSubject>,
}

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

impl ClientSession {
    pub fn new(kind: PipeKind, pid: i32, image: impl Into<String>) -> Self {
        Self {
            kind,
            pid,
            image: image.into(),
            purge_tokens: HashMap::new(),
            mcp_claim: None,
            mcp_client: None,
            created: None,
            id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            peer: None,
            relock_ok: false,
            own_rule: false,
            http: false,
            gate_sub_caller: None,
            gate_locks: 0,
            internal: false,
            read_sub: None,
        }
    }

    #[doc(hidden)]
    pub fn set_created_for_test(&mut self, created: u64) {
        self.created = Some(created);
    }

    // PRIVACY: only for sessions that BetterRecall opens inside its own process, such as Recall Gate steps; no pipe or HTTP session gets it.
    pub fn set_internal(&mut self) {
        self.internal = true;
    }

    pub fn set_relock_ok(&mut self, on: bool) {
        self.relock_ok = on;
    }

    // PRIVACY: only for a Recall Gate rule that the user saved and that no other program started; it may pause, resume, save a replay and free the GPU without `ipc.allowControl`.
    pub fn set_own_rule(&mut self, on: bool) {
        self.own_rule = on;
    }

    pub fn pipe_label(&self) -> &'static str {
        if self.http {
            return "http";
        }
        match self.kind {
            PipeKind::Ui => "ui",
            PipeKind::Mcp => "mcp",
            PipeKind::Public => "ipc",
        }
    }
}

struct PurgeTicket {
    scope: Option<PurgeScope>,
    expires: Instant,
    span: Option<ChronoDuration>,
}

struct ActiveExportGuard<'a>(&'a AtomicUsize);

impl<'a> ActiveExportGuard<'a> {
    fn acquire(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for ActiveExportGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct DescribeTicket {
    capture_id: String,
    image: OutgoingImage,
    expires: Instant,
    drop_at: Instant,
    provider: String,
    endpoint: String,
    model: String,
}

impl Drop for DescribeTicket {
    fn drop(&mut self) {
        self.image.bytes.zeroize();
    }
}

impl DescribeTicket {
    fn matches(&self, ai: &br_contracts::AiSettings) -> bool {
        self.provider == ai.provider
            && self.endpoint == AiDefaults::effective_endpoint(ai)
            && self.model == AiDefaults::effective_model(ai)
    }
}

type DescribeTickets = Arc<Mutex<HashMap<u64, HashMap<String, DescribeTicket>>>>;

fn clear_describe_tickets(tickets: &DescribeTickets, epoch: &AtomicU64) {
    let all = {
        let mut g = tickets.lock().unwrap_or_else(|e| e.into_inner());
        epoch.fetch_add(1, Ordering::AcqRel);
        std::mem::take(&mut *g)
    };
    drop(all);
}

fn sweep_expired_tickets(
    all: &mut HashMap<u64, HashMap<String, DescribeTicket>>,
    now: Instant,
) -> Option<Instant> {
    let mut next: Option<Instant> = None;
    for m in all.values_mut() {
        m.retain(|_, t| t.drop_at > now);
        for t in m.values() {
            next = Some(next.map_or(t.drop_at, |n| n.min(t.drop_at)));
        }
    }
    all.retain(|_, m| !m.is_empty());
    next
}

fn ensure_describe_sweeper(tickets: &DescribeTickets, running: &Arc<AtomicBool>) {
    if running.swap(true, Ordering::AcqRel) {
        return;
    }
    let weak = Arc::downgrade(tickets);
    let flag = running.clone();
    let spawned = thread::Builder::new()
        .name("BetterRecall.DescribeExpiry".to_string())
        .spawn(move || {
            loop {
                let Some(t) = weak.upgrade() else {
                    flag.store(false, Ordering::Release);
                    return;
                };
                let next = {
                    let mut g = t.lock().unwrap_or_else(|e| e.into_inner());
                    let next = sweep_expired_tickets(&mut g, Instant::now());
                    if next.is_none() {
                        flag.store(false, Ordering::Release);
                    }
                    next
                };
                drop(t);
                let Some(at) = next else {
                    return;
                };
                thread::sleep(
                    at.saturating_duration_since(Instant::now()) + Duration::from_millis(20),
                );
            }
        });
    if spawned.is_err() {
        running.store(false, Ordering::Release);
    }
}

struct SessionTicketsGuard<'a> {
    tickets: &'a DescribeTickets,
    id: u64,
}

impl Drop for SessionTicketsGuard<'_> {
    fn drop(&mut self) {
        let gone = self
            .tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
        drop(gone);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subscription {
    None,
    Status,
    Captures,
    Gate,
}

pub type StreamProducer = Box<dyn FnOnce(&mut dyn FnMut(String)) + Send>;

pub struct Reply {
    pub line: String,
    pub subscribe: Subscription,
    pub close: bool,
    pub stream: Option<StreamProducer>,
}

impl Reply {
    pub fn ok(json: String) -> Self {
        Self {
            line: Envelope::ok_raw(&json),
            subscribe: Subscription::None,
            close: false,
            stream: None,
        }
    }

    pub fn is_ok(&self) -> bool {
        self.line.starts_with("{\"ok\":true")
    }

    pub fn ok_wiped(mut json: String) -> Self {
        let r = Self::ok_ref(&json);
        json.zeroize();
        r
    }

    fn ok_ref(json: &str) -> Self {
        Self {
            line: Envelope::ok_raw(json),
            subscribe: Subscription::None,
            close: false,
            stream: None,
        }
    }

    pub fn err(msg: &str) -> Self {
        Self {
            line: Envelope::error(msg),
            subscribe: Subscription::None,
            close: false,
            stream: None,
        }
    }

    pub fn stream(f: impl FnOnce(&mut dyn FnMut(String)) + Send + 'static) -> Self {
        Self {
            line: String::new(),
            subscribe: Subscription::None,
            close: false,
            stream: Some(Box::new(f)),
        }
    }

    pub fn err_code(code: &str, message: &str) -> Self {
        Self { line: Envelope::error_code(code, message), ..Self::err("") }
    }

    pub fn err_close(msg: &str) -> Self {
        Self {
            line: Envelope::error(msg),
            subscribe: Subscription::None,
            close: true,
            stream: None,
        }
    }
}

fn envelope_emitter<T: serde::Serialize, F: FnMut(String) + ?Sized>(
    emit_line: &mut F,
) -> impl FnMut(T) + '_ {
    move |e: T| {
        if let Ok(line) = Envelope::ok(&e) {
            emit_line(line);
        }
    }
}

pub type StoreFn = Arc<dyn Fn() -> Option<Arc<EncryptedStore>> + Send + Sync>;
pub type PurgeAllFn = Arc<dyn Fn(&CancelToken) -> i32 + Send + Sync>;
pub type ClockFn = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;
pub type MonotonicClockFn = Arc<dyn Fn() -> Instant + Send + Sync>;

pub struct CommandDeps {
    pub settings: Arc<SettingsStore>,
    pub store: StoreFn,
    pub keys: Arc<KeyVault>,
    pub agent: Arc<dyn AgentControl>,
    pub embedder: Arc<dyn QueryEmbedder>,
    pub thumbnailer: Arc<dyn Thumbnailer>,
    pub purge_all: PurgeAllFn,
    pub purge_all_undeleted: Option<Arc<dyn Fn() -> i32 + Send + Sync>>,
    pub blobs: Option<Arc<BlobCipher>>,
    pub home: Option<PathBuf>,
    pub password: Option<Arc<UnlockPassword>>,
    pub ai_key: Option<Arc<ApiKeyStore>>,
    pub describer: Option<Arc<CloudDescriber>>,
    pub redactor: Option<Arc<dyn DescribeRedactor>>,
    pub chat_http: Option<Arc<ProviderHttp>>,
    pub chat_providers: Option<ProviderFactoryFn>,
}

type RemovedHandler = Arc<dyn Fn(&PurgeNotice) + Send + Sync>;
type EpochStamp = Mutex<(Option<Instant>, u64)>;

struct LeavePassphrase {
    to: String,
    at: Instant,
    epoch: u64,
}

pub type WorkPass = Box<dyn std::any::Any + Send>;
pub type WorkGate = Arc<dyn Fn() -> Option<WorkPass> + Send + Sync>;

pub struct CommandProcessor {
    d: CommandDeps,
    backup: std::sync::OnceLock<Arc<crate::backup::service::BackupService>>,
    mcp_gate: Arc<McpGate>,
    mcp_rules_read: Mutex<HashMap<(String, String), String>>,
    mcp_redaction: Mutex<Option<RedactionOptions>>,
    gate_callers: Arc<GateCallers>,
    read_access: Arc<ReadAccess>,
    // LOCK: one read question at a time; taken before the prompt lock of the agent, never the other way round.
    read_turn: Mutex<()>,
    me: OnceLock<Weak<CommandProcessor>>,
    local_api: Arc<LocalApiShared>,
    connect_audit: AuditThrottle,
    last_unlock: EpochStamp,
    last_presence: EpochStamp,
    gate_reviewed: Mutex<Option<String>>,
    last_identity: EpochStamp,
    last_no_hello_purge: EpochStamp,
    proven_local: Mutex<HashSet<String>>,
    last_no_hello_purge_pw: EpochStamp,
    now: Mutex<ClockFn>,
    status_heartbeat_ms: AtomicI64,
    idle_timeout_override_ms: AtomicI64,
    cold_embed_wait_ms: AtomicI64,
    chat: Option<Arc<ChatService>>,
    public_searches: Mutex<VecDeque<Instant>>,
    mcp_searches: Mutex<VecDeque<Instant>>,
    embedded_words: Mutex<VecDeque<Instant>>,
    monotonic_now: Mutex<MonotonicClockFn>,
    purge_all_epoch: AtomicI32,
    gate_sub_epoch: Arc<AtomicU64>,
    removed_listeners: Arc<Mutex<Vec<(u64, RemovedHandler)>>>,
    next_removed_id: AtomicU64,
    lock_cts: Arc<Mutex<CancelSource>>,
    ai_cts: Arc<Mutex<CancelSource>>,
    unlocked_with_recovery: AtomicBool,
    leave_passphrase: Mutex<Option<LeavePassphrase>>,
    active_exports: AtomicUsize,
    active_work: AtomicUsize,
    work_held: AtomicBool,
    work_gate: Mutex<Option<WorkGate>>,
    ui_status_streams: AtomicUsize,
    describe_tickets: DescribeTickets,
    describe_epoch: Arc<AtomicU64>,
    pipe_lock_epoch: Arc<AtomicU64>,
    describe_sweeper: Arc<AtomicBool>,
    _guards: Vec<ListenerGuard>,
}

impl CommandProcessor {
    pub const APP_VERSION: &'static str = env!("CARGO_PKG_VERSION");
    pub const PROTOCOL: i32 = 1;
    pub const UI_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
    pub const UI_MAX_RESULTS: i32 = 500;
    pub const MAX_REMOVED_IDS: usize = 500;
    pub const COLD_EMBED_WAIT: Duration = Duration::from_secs(3);
    pub const EMBED_WORDS_MAX_CHARS: usize = 200;
    pub const EMBED_WORDS_PER_SECOND: usize = 5;
    pub const EMBED_WORDS_WAIT: Duration = Duration::from_secs(15);
    pub const WARM_EMBED_WAIT: Duration = Duration::from_secs(4);
    pub const VECTOR_EMBED_WAIT: Duration = Duration::from_secs(20);
    pub const DESCRIBE_TICKET_TTL: Duration = Duration::from_secs(120);

    pub const USAGE_SEARCH: &'static str = "Usage: search <text> | search <json>";
    pub const USAGE_LATEST: &'static str = "Usage: latest [1-20]";
    pub const USAGE_GET: &'static str = "Usage: get <id>";
    pub const USAGE_PAUSE: &'static str = "Usage: pause [seconds]";
    pub const USAGE_GPU: &'static str = "Usage: gpu | gpu yield <seconds> [name] | gpu release";
    pub const USAGE_REPLAY_PUBLIC: &'static str = "Usage: replay save | replay list";
    pub const USAGE_PURGE: &'static str = "Usage: purge last <seconds> | purge range <from> <to> | purge app <name> | purge site <host> | purge id <id> | purge confirm <token>";
    pub const USAGE_PURGE_UI: &'static str = "Usage: purge last <seconds> | purge range <from> <to> | purge app <name> | purge site <host> | purge id <id> | purge all | purge confirm <token>";
    pub const USAGE_FACETS: &'static str = "Usage: facets [<from> <to>]";
    pub const USAGE_HISTORY: &'static str =
        "Usage: history | history add <text> | history delete <text> | history clear";
    pub const USAGE_SUBSCRIBE: &'static str = "Usage: subscribe [captures]";
    pub const USAGE_THUMB: &'static str = "Usage: thumb <id> [width]";
    pub const USAGE_KEYFRAME: &'static str = "Usage: keyframe <id>";
    pub const USAGE_INFO: &'static str = "Usage: info <id>";
    pub const USAGE_TIMELINE: &'static str = "Usage: timeline <from> <to> [limit] | timeline days <start> <start> ...";
    pub const USAGE_SETTINGS: &'static str =
        "Usage: settings get | settings effective | settings set <json> | settings reset";
    pub const ERR_NOTHING_TO_RESET: &'static str =
        "settings.json loaded; there is nothing to reset.";
    pub const USAGE_REPLAY: &'static str =
        "Usage: replay save | replay list | replay read <id> <offset> | replay export <id> <path> | replay delete <id>";
    pub const USAGE_AUDIT: &'static str = "Usage: audit [limit]";
    pub const USAGE_BENCH: &'static str =
        "Usage: bench | bench full | bench last | bench cancel | bench remember <json> | bench undo";
    pub const USAGE_EXPORT: &'static str = "Usage: export <json>";
    pub const USAGE_LOGS_EXPORT: &'static str = "Usage: logs-export <json>";
    pub const ERR_LOCKED: &'static str = "Store is locked.";
    pub const ERR_NOT_OPEN: &'static str = "Store is not open.";
    pub const ERR_HISTORY_NEWER: &'static str =
        "This history was made by a newer version of BetterRecall. Update BetterRecall to use it.";
    pub const ERR_HISTORY_UNREADABLE: &'static str = "This history is damaged. Restore a backup in BetterRecall.";
    pub const ERR_RESUME_LOCKED: &'static str = "Still paused after the panic key. Unlock BetterRecall to resume.";
    pub const ERR_NOT_FOUND: &'static str = "Not found.";
    pub const ERR_INTERNAL: &'static str = "Internal error.";
    pub const ERR_REPLAY_DRIVE_FULL: &'static str = "The drive is full, so the replay was not saved. Free up some space, then try again.";
    pub const ERR_DRIVE_FULL: &'static str = "Export failed: the drive is full.";
    pub const ERR_RATE: &'static str = "Rate limit exceeded.";
    pub const ERR_TOKEN: &'static str = "Invalid or expired token.";
    pub const ERR_JSON: &'static str = "Invalid JSON.";
    pub const ERR_CONTROL_OFF: &'static str = "Control is off (config ipc.allowControl).";
    pub const ERR_PURGE_OFF: &'static str = "Purge is off (config ipc.allowPurge).";
    pub const ERR_THUMBS_OFF: &'static str = "Thumbnails are off (config ipc.allowThumbnails).";
    pub const ERR_UNLOCK_CANCELLED: &'static str = "Unlock cancelled.";
    pub const ERR_WRONG_PASSPHRASE: &'static str = "Wrong passphrase.";
    pub const ERR_UNLOCK_REQUIRED: &'static str = "Unlock required.";
    pub const ERR_PRESENCE_REQUIRED: &'static str = "Presence confirmation required.";
    pub const PRESENCE_HELLO_MESSAGE: &'static str =
        "Confirm it is you to lower BetterRecall's privacy protection";
    pub const USAGE_PASSWORD: &'static str = "Usage: password | password set <json> | password clear <json> | password setup <json> | password reset <json>";
    pub const ERR_PASSWORD_ALREADY_SET: &'static str =
        "An unlock password is already set. Use Forgot password to reset it.";
    pub const ERR_SETUP_NOT_NEEDED: &'static str =
        "Windows Hello works on this PC. Unlock with it, then set a password in Settings.";
    pub const USAGE_AI: &'static str = "Usage: ai | ai setkey <key> | ai clearkey | ai probe [port|endpoint] [key] | ai detect | ai ruleassist-preview <json> | ai ruleassist-send <json> | ai ruleassist-result <json>";
    pub const USAGE_INTEGRATIONS: &'static str = "Usage: integrations secrets | integrations setsecret <name> <value> | integrations clearsecret <name> | integrations localapi | integrations localapi-token";
    pub const ERR_SECRET_RULE: &'static str = "Secret names use a-z, 0-9, _ and - (up to 32). Secrets are 1 to 4096 printable characters with no spaces.";
    pub const USAGE_DESCRIBE: &'static str = "Usage: describe preview <id> | describe send <token>";
    pub const USAGE_CHAT: &'static str = "Usage: chat list | chat get <id> | chat send <json> | chat approve <json> | chat deny <token> | chat rename <json> | chat delete <id> | chat bypass <json> | chat clear";
    pub const USAGE_MODELS: &'static str =
        "Usage: models list | models download <full|minimal|lite|<id>> | models remove <id> | models cancel";
    pub const ERR_MODELS_BUSY: &'static str = "A model download is already running.";
    pub const ERR_AUDIO_MODELS: &'static str = "Audio models are not installed.";
    pub const USAGE_UPDATE: &'static str =
        "Usage: update status | update check | update download | update apply";
    pub const ERR_UPDATE_INSTALLING: &'static str = "BetterRecall is installing an urgent update. Try again in a minute.";
    pub const ERR_UPDATE_BUSY: &'static str = "An update download is already running.";
    pub const ERR_UPDATE_RUNNING_FOR_MODELS: &'static str = "An update download is running.";
    pub const ERR_MODELS_RUNNING_FOR_UPDATE: &'static str = "A model download is running.";
    pub const ERR_UPDATE_APPLYING_FOR_MODELS: &'static str =
        "An update is being installed. Download the models after BetterRecall restarts.";
    pub const ERR_WRONG_PASSWORD: &'static str = "Wrong password.";
    pub const ERR_NO_PASSWORD: &'static str = "No unlock password is set.";
    pub const ERR_PASSWORD_RULE: &'static str = "Password must be 6 to 256 characters.";
    pub const ERR_PASSWORD_IN_USE: &'static str = "Password in use (config security.unlockMethod).";
    pub const ERR_PASSWORD_SAVE: &'static str = "Could not save the password.";
    pub const ERR_PASSWORD_REMOVE: &'static str = "Could not remove the password.";
    pub const ERR_HELLO_MISSING: &'static str =
        "Windows Hello is not available: unlock with the password (config security.unlockMethod).";
    pub const ERR_HELLO_NOT_CONFIGURED: &'static str = "Windows Hello is not set up.";
    pub const ERR_HELLO_DISABLED_BY_POLICY: &'static str = "Windows Hello is disabled by policy.";
    pub const ERR_HELLO_DEVICE_BUSY: &'static str = "Windows Hello is busy. Try again.";
    pub const ERR_HELLO_RETRIES_EXHAUSTED: &'static str =
        "Too many Windows Hello attempts. Try again later.";
    pub const ERR_HELLO_TIMED_OUT: &'static str = "Windows Hello timed out. Try again.";
    pub const ERR_PASSPHRASE_RULE: &'static str = "A new passphrase must be 8 to 1024 characters.";
    pub const ERR_PASSPHRASE_FIRST: &'static str = "Set the passphrase first: with security.unlockMethod hello, unlock with the new passphrase, then switch to password.";
    pub const ERR_PASSPHRASE_NEEDED: &'static str =
        "Unlock with the data-key passphrase to change security.keyProtection.";
    pub const ERR_PASSPHRASE_NEEDS_HELLO: &'static str =
        "Passphrase key protection with security.unlockMethod hello requires Windows Hello.";
    pub const USAGE_PASSPHRASE: &'static str =
        "Usage: passphrase verify <json> | passphrase rescue <json>";
    pub const USAGE_RECOVERY: &'static str =
        "Usage: recovery | recovery create | recovery remove | recovery unlock <json>";
    pub const USAGE_BYPASS: &'static str = "Usage: bypass | bypass {\"features\":[...],\"minutes\":5,\"longConfirmed\":false} | bypass off [all|<feature>,<feature>] | bypass end <id>";
    pub const ERR_BYPASS_LONG: &'static str = "Confirm the long time first.";
    pub const ERR_BYPASS_END_NOT_SAVED: &'static str =
        "Bypass permissions is off, but this could not be saved. BetterRecall keeps trying.";
    pub const ERR_NO_METHOD: &'static str = "This needs Windows Hello or an unlock password.";
    pub const USAGE_NOTICE: &'static str = "Usage: notice dismiss <code> | notice retry amd";
    pub const USAGE_CAPTURE: &'static str = "Usage: capture recheck";
    pub const USAGE_OCR: &'static str = "Usage: ocr retry";
    pub const USAGE_REINDEX: &'static str = "Usage: reindex start|stop";
    pub const USAGE_OS_INTEGRITY: &'static str = "Usage: os-integrity | os-integrity run | os-integrity ignore <check> <fingerprint> | os-integrity unignore <check> <fingerprint> | os-integrity ignore-all";
    pub const ERR_WRONG_RECOVERY_CODE: &'static str = "Wrong recovery code.";
    pub const ERR_NO_RECOVERY_CODE: &'static str = "No recovery code is set.";
    pub const ERR_EARLIER_RECOVERY_CODE: &'static str = "This code belongs to an earlier history.";
    pub const ERR_KEY_FILE_WRITE: &'static str = "The key file could not be written.";
    pub const ERR_RECOVERY_BUSY: &'static str = "A file of your history is in use. Try again.";
    pub const ERR_PURGE_CONFIRM_DELETE: &'static str =
        "Type DELETE to confirm purging without Windows Hello.";
    pub const ERR_WRONG_ACCOUNT: &'static str = KeyVault::ERR_WRONG_ACCOUNT;
    pub const ERR_TOO_MANY_PREFIX: &'static str = "Too many attempts. Try again in ";
    pub const ERR_AI_OFF: &'static str = "Cloud describe is off (config ai.enabled).";
    pub const ERR_NO_API_KEY: &'static str = "API key not set.";
    pub const ERR_LOCAL_NO_VISION: &'static str = "The Local AI model is not marked as a vision model (config ai.localVision).";
    pub const ERR_RULE_ASSIST_OFF: &'static str = "AI Rule Assist is off (config ai.enabled, ai.ruleAssist).";
    pub const ERR_AI_ASK_OFF: &'static str = "AI Ask is off (config ai.enabled, ai.askEnabled).";
    pub const ERR_RULE_ASSIST_GATE_OFF: &'static str = "Recall Gate is off.";
    pub const ERR_RULE_ASSIST_SIZE: &'static str = "Request is empty or the rule or request is too long.";
    pub const ERR_API_KEY_RULE: &'static str = "Invalid API key.";
    pub const ERR_API_KEY_REMOVE: &'static str = "Could not remove the API key.";
    pub const ERR_REDO: &'static str = "BetterRecall is checking this screen again. Try again later.";
    pub const ERR_NO_IMAGE: &'static str = "No image to describe.";
    pub const ERR_DESCRIBE_CHANGED: &'static str =
        "The AI settings changed after the preview. Open the preview again.";
    pub const ERR_PROVIDER_UNREACHABLE: &'static str = "Provider unreachable.";
    pub const ERR_PROVIDER_TIMEOUT: &'static str = "Provider timed out.";
    pub const ERR_PURGED_DURING: &'static str =
        "A purge ran during the export; nothing was written.";
    pub const ERR_REPLAY_OFF: &'static str = "Instant replay is off.";
    pub const ERR_NOT_IN_LITE: &'static str = "Not in BetterRecall Lite.";

    pub const REPLAY_PURGE_REFUSALS: [&'static str; 2] = [
        "Purge all is running.",
        "A purge ran during the replay save; the clip was discarded.",
    ];

    const PUBLIC_VERBS: [&'static str; 17] = [
        "ping",
        "version",
        "help",
        "status",
        "search",
        "latest",
        "get",
        "thumb",
        "subscribe",
        "pause",
        "resume",
        "purge",
        "gpu",
        "lock",
        "replay",
        "pauses",
        "gate",
    ];
    const MCP_VERBS: [&'static str; 9] = [
        "ping", "version", "status", "search", "latest", "get", "tools", "client", "tool",
    ];
    pub const USAGE_PRESENCE: &'static str = "Usage: presence foreground|background|activity";
    pub const USAGE_HELLO_OWNER: &'static str = "Usage: hello-owner <window handle>";
    const UI_ONLY_VERBS: [&'static str; 38] = [
        "backup",
        "program-ask",
        "read-access",
        "bypass",
        "unlock",
        "confirm-presence",
        "hello-owner",
        "logs-export",
        "presence",
        "consent",
        "settings",
        "performance",
        "timeline",
        "keyframe",
        "info",
        "panic",
        "audit",
        "bench",
        "facets",
        "history",
        "password",
        "passphrase",
        "recovery",
        "notice",
        "capture",
        "ocr",
        "reindex",
        "embed-words",
        "embedding-switch-estimate",
        "ai",
        "describe",
        "export",
        "chat",
        "models",
        "update",
        "os-integrity",
        "mcp-approvals",
        "integrations",
    ];
    const GUARDED_SETTING_GROUPS: [&'static str; 12] = [
        "security",
        "ai",
        "ipc",
        "mcp",
        "privacy",
        "ocr",
        "retention",
        "storage",
        "replay",
        "index",
        "audio",
        "keyframes",
    ];
    const GUARDED_SETTING_KEYS: [(&'static str, &'static str); 2] =
        [("inference", "modelDir"), ("inference", "edition")];
    const SENDABLE_MIMES: [&'static str; 4] =
        ["image/jpeg", "image/png", "image/webp", "image/gif"];
    const BENCH_WORDS: [&'static str; 10] = [
        "report", "invoice", "meeting", "email", "design", "photo", "budget", "release", "draft",
        "ticket",
    ];

    pub fn err_too_many(seconds: i32) -> String {
        format!("{}{seconds} s.", Self::ERR_TOO_MANY_PREFIX)
    }

    pub fn err_presence_required(keys: &[&str]) -> String {
        if keys.is_empty() {
            Self::ERR_PRESENCE_REQUIRED.to_string()
        } else {
            format!("{} ({})", Self::ERR_PRESENCE_REQUIRED, keys.join(", "))
        }
    }

    pub fn new(deps: CommandDeps) -> Self {
        let lock_cts = Arc::new(Mutex::new(CancelSource::new()));
        let mut guards = Vec::new();

        let lock_cts_status = lock_cts.clone();
        let lock_cts_panic = lock_cts.clone();
        let ai_cts = Arc::new(Mutex::new(CancelSource::new()));
        let ai_cts_status = ai_cts.clone();
        let ai_cts_panic = ai_cts.clone();
        let describe_tickets: DescribeTickets = Arc::new(Mutex::new(HashMap::new()));
        let tickets_status = describe_tickets.clone();
        let tickets_panic = describe_tickets.clone();
        let describe_epoch = Arc::new(AtomicU64::new(0));
        let epoch_status = describe_epoch.clone();
        let epoch_panic = describe_epoch.clone();
        let pipe_lock_epoch = Arc::new(AtomicU64::new(0));
        let pipe_epoch_status = pipe_lock_epoch.clone();
        let pipe_epoch_panic = pipe_lock_epoch.clone();
        let agent_for_status = deps.agent.clone();
        let mcp_gate = Arc::new(McpGate::new(deps.home.as_deref()));
        let gate_status = mcp_gate.clone();
        let gate_panic = mcp_gate.clone();
        let gate_callers = Arc::new(GateCallers::new());
        let gate_callers_status = gate_callers.clone();
        let gate_callers_panic = gate_callers.clone();
        let read_access = Arc::new(ReadAccess::default());
        let reads_status = read_access.clone();
        let reads_panic = read_access.clone();
        let gate_sub_epoch = Arc::new(AtomicU64::new(0));
        let gate_sub_panic = gate_sub_epoch.clone();

        let chat = deps.ai_key.as_ref().map(|keys| {
            let settings_fn = deps.settings.clone();
            let store_fn = deps.store.clone();
            let agent_for_store = deps.agent.clone();
            let keys_for_api = keys.clone();
            let settings_for_api = deps.settings.clone();
            Arc::new(ChatService::new(ChatDeps {
                settings: Arc::new(move || settings_fn.effective()),
                store: Arc::new(move || {
                    if !agent_for_store.is_unlocked() {
                        return None;
                    }
                    store_fn()
                }),
                embedder: deps.embedder.clone(),
                thumbnailer: deps.thumbnailer.clone(),
                api_key: Arc::new(move || keys_for_api.read(&settings_for_api.current().ai)),
                http: deps
                    .chat_http
                    .clone()
                    .unwrap_or_else(|| Arc::new(ProviderHttp::new())),
                providers: deps
                    .chat_providers
                    .clone()
                    .unwrap_or_else(ChatDeps::default_providers),
                image_redactor: deps.redactor.clone(),
                text_redactor: ChatDeps::default_text_redactor(),
                bypass: deps.settings.bypass().clone(),
                audit: ChatDeps::noop_audit(),
            }))
        });

        if let Some(ref c) = chat {
            let agent_for_local = deps.agent.clone();
            c.set_local_outcome(Arc::new(move |f: Option<&crate::ai::provider_http::ChatFailure>| {
                agent_for_local.note_local_ai(f.map(|f| f.code.as_str()));
            }));
        }
        let chat_for_status = chat.clone();
        let pipes_were_open = AtomicBool::new(agent_for_status.is_unlocked_for_pipes());
        let was_locked = AtomicBool::new(deps.agent.get_status().locked);
        guards.push(deps.agent.on_status_changed(Arc::new(move |st| {
            if st.locked {
                if !was_locked.swap(true, Ordering::AcqRel) {
                    pipe_epoch_status.fetch_add(1, Ordering::AcqRel);
                }
                clear_describe_tickets(&tickets_status, &epoch_status);
                cancel_lock_cts(&ai_cts_status);
                if let Some(ref c) = chat_for_status {
                    c.stop_all();
                    c.forget_approvals();
                }
            }
            if !st.locked {
                was_locked.store(false, Ordering::Release);
            }
            let pipes_open = agent_for_status.is_unlocked_for_pipes();
            if !pipes_open && pipes_were_open.swap(false, Ordering::AcqRel) {
                pipe_epoch_status.fetch_add(1, Ordering::AcqRel);
                cancel_lock_cts(&lock_cts_status);
                gate_status.clear_temporary();
                gate_callers_status.clear();
                reads_status.clear_temporary();
            } else if pipes_open {
                pipes_were_open.store(true, Ordering::Release);
            }
        })));

        let chat_for_panic = chat.clone();
        let store_for_panic = deps.store.clone();
        let settings_for_panic = deps.settings.clone();
        let store_ends_panic = deps.store.clone();
        guards.push(deps.agent.on_panicked(Arc::new(move || {
            settings_for_panic.bypass().end_all();
            if let Err(e) = settings_for_panic.end_bypass(&BypassFeature::ALL, store_ends_panic().as_deref()) {
                Log::warn_err("panic: bypass end not saved, tried again", &e);
            }
            pipe_epoch_panic.fetch_add(1, Ordering::AcqRel);
            gate_sub_panic.fetch_add(1, Ordering::AcqRel);
            cancel_lock_cts(&lock_cts_panic);
            cancel_lock_cts(&ai_cts_panic);
            clear_describe_tickets(&tickets_panic, &epoch_panic);
            gate_panic.clear_temporary();
            gate_callers_panic.clear();
            reads_panic.clear_temporary();
            if let Some(ref c) = chat_for_panic {
                c.clear();
            }
            if let Some(st) = store_for_panic()
                && let Err(e) = st.delete_chats(None)
            {
                Log::warn_err("panic chat delete", &e.to_string());
            }
        })));

        if let Some(ref c) = chat {
            let chat_for_settings = c.clone();
            let ai_cts_settings = ai_cts.clone();
            guards.push(deps.settings.on_changed_guarded(move |s| {
                if !s.ai.enabled {
                    cancel_lock_cts(&ai_cts_settings);
                }
                if !AiDefaults::ask_on(&s.ai) {
                    chat_for_settings.stop_all();
                }
            }));
        }

        {
            // PRIVACY: temporary approvals end when their tool or way in is turned off.
            let (images, reads) = (mcp_gate.clone(), read_access.clone());
            let bypass = deps.settings.bypass().clone();
            guards.push(deps.settings.on_changed_guarded(move |s| {
                images.keep_temporary(|tool| s.mcp.enabled && s.mcp.tool_on(tool));
                for mcp in [true, false] {
                    if !reads::way_in_on(s, mcp) {
                        reads.clear_for(mcp);
                        bypass.end_way_in(mcp);
                    }
                }
            }));
        }

        let local_api = Arc::new(LocalApiShared::new(deps.home.as_deref()));
        Self {
            d: deps,
            backup: std::sync::OnceLock::new(),
            mcp_gate,
            mcp_rules_read: Mutex::new(HashMap::new()),
            mcp_redaction: Mutex::new(None),
            gate_callers,
            read_access,
            read_turn: Mutex::new(()),
            me: OnceLock::new(),
            local_api,
            connect_audit: AuditThrottle::new(Duration::from_secs(60), 30, 512),
            last_unlock: Mutex::new((None, 0)),
            last_presence: Mutex::new((None, 0)),
            gate_reviewed: Mutex::new(None),
            last_identity: Mutex::new((None, 0)),
            last_no_hello_purge: Mutex::new((None, 0)),
            proven_local: Mutex::new(HashSet::new()),
            last_no_hello_purge_pw: Mutex::new((None, 0)),
            now: Mutex::new(Arc::new(Utc::now)),
            status_heartbeat_ms: AtomicI64::new(60_000),
            idle_timeout_override_ms: AtomicI64::new(0),
            cold_embed_wait_ms: AtomicI64::new(Self::COLD_EMBED_WAIT.as_millis() as i64),
            chat,
            public_searches: Mutex::new(VecDeque::new()),
            mcp_searches: Mutex::new(VecDeque::new()),
            embedded_words: Mutex::new(VecDeque::new()),
            monotonic_now: Mutex::new(Arc::new(Instant::now)),
            purge_all_epoch: AtomicI32::new(0),
            gate_sub_epoch,
            removed_listeners: Arc::new(Mutex::new(Vec::new())),
            next_removed_id: AtomicU64::new(1),
            lock_cts,
            ai_cts,
            unlocked_with_recovery: AtomicBool::new(false),
            leave_passphrase: Mutex::new(None),
            active_exports: AtomicUsize::new(0),
            active_work: AtomicUsize::new(0),
            work_held: AtomicBool::new(false),
            work_gate: Mutex::new(None),
            ui_status_streams: AtomicUsize::new(0),
            describe_tickets,
            describe_epoch,
            pipe_lock_epoch,
            describe_sweeper: Arc::new(AtomicBool::new(false)),
            _guards: guards,
        }
    }

    pub fn describe_ticket_count(&self) -> usize {
        self.describe_tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(HashMap::len)
            .sum()
    }

    pub fn is_export_running(&self) -> bool {
        self.active_exports.load(Ordering::Acquire) > 0
    }

    pub fn is_work_running(&self) -> bool {
        self.active_work.load(Ordering::SeqCst) > 0 || self.is_export_running()
    }

    pub fn is_work_held(&self) -> bool {
        self.work_held.load(Ordering::SeqCst)
    }

    pub fn hold_work(&self, on: bool) {
        self.work_held.store(on, Ordering::SeqCst);
    }

    pub fn set_work_gate(&self, gate: Option<WorkGate>) {
        *self.work_gate.lock().unwrap_or_else(|e| e.into_inner()) = gate;
    }

    pub fn has_work_gate(&self) -> bool {
        self.work_gate.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    // LOCK: keep what this returns until the work counts as running (or has ended).
    pub fn enter_work(&self) -> Result<Option<WorkPass>, &'static str> {
        if self.is_work_held() {
            return Err(Self::ERR_UPDATE_INSTALLING);
        }
        let gate = self.work_gate.lock().unwrap_or_else(|e| e.into_inner()).clone();
        gate.map(|g| g().ok_or(Self::ERR_UPDATE_INSTALLING)).transpose()
    }

    fn is_work(line: &str) -> bool {
        let mut words = line.split_whitespace().map(str::to_ascii_lowercase);
        let (verb, sub) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
        match verb.as_str() {
            "purge" | "export" | "logs-export" => true,
            "replay" => matches!(sub.as_str(), "save" | "export" | "delete"),
            "backup" => !matches!(sub.as_str(), "" | "status" | "cancel"),
            _ => false,
        }
    }

    pub fn set_now_for_test(&self, now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) {
        *self.now.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(now);
    }

    pub fn set_monotonic_now_for_test(&self, now: impl Fn() -> Instant + Send + Sync + 'static) {
        *self.monotonic_now.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(now);
    }

    fn monotonic_now(&self) -> Instant {
        let f = self
            .monotonic_now
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        f()
    }

    pub fn set_status_heartbeat_for_test(&self, dur: Duration) {
        self.status_heartbeat_ms
            .store(dur.as_millis() as i64, Ordering::Release);
    }

    pub fn set_idle_timeout_for_test(&self, dur: Option<Duration>) {
        let ms = dur.map(|d| d.as_millis().max(1) as i64).unwrap_or(0);
        self.idle_timeout_override_ms.store(ms, Ordering::Release);
    }

    pub fn set_cold_embed_wait_for_test(&self, dur: Duration) {
        self.cold_embed_wait_ms
            .store(dur.as_millis().max(1) as i64, Ordering::Release);
    }

    pub fn set_chat_idle_timeout_for_test(&self, dur: Duration) {
        if let Some(ref c) = self.chat {
            c.set_idle_timeout_for_test(dur);
        }
    }

    fn now(&self) -> DateTime<Utc> {
        let f = self.now.lock().unwrap_or_else(|e| e.into_inner()).clone();
        f()
    }

    fn settings(&self) -> Settings {
        self.d.settings.current()
    }

    fn live(&self) -> Settings {
        self.d.settings.effective()
    }

    pub fn on_store_purged(&self, n: &PurgeNotice) {
        if n.by_user() {
            self.gate_sub_epoch.fetch_add(1, Ordering::AcqRel);
        }
        if n.reason == "all" {
            self.purge_all_epoch.fetch_add(1, Ordering::AcqRel);
        }
        if !n.ids.is_empty() || n.from.is_some() {
            let handlers: Vec<RemovedHandler> = self
                .removed_listeners
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(_, h)| h.clone())
                .collect();
            for h in handlers {
                h(n);
            }
        }
        if let Some(ref chat) = self.chat
            && (!n.ids.is_empty() || n.from.is_some())
        {
            let gone: HashSet<String> = n.ids.iter().cloned().collect();
            chat.forget_captures(|id| gone.contains(id), n.from, n.to);
        }
    }

    pub fn removed_event_for(n: &PurgeNotice) -> RemovedEvent {
        if n.ids.len() > Self::MAX_REMOVED_IDS {
            RemovedEvent {
                event: "removed".to_string(),
                reason: n.reason.clone(),
                ids: Vec::new(),
                from: n.from,
                to: n.to,
                truncated: true,
            }
        } else {
            RemovedEvent {
                event: "removed".to_string(),
                reason: n.reason.clone(),
                ids: n.ids.clone(),
                from: n.from,
                to: n.to,
                truncated: false,
            }
        }
    }

    pub fn purge_app_name(name: &str) -> String {
        let mut n = name.trim();
        if let Some(pos) = n.rfind(['\\', '/']) {
            n = &n[pos + 1..];
        }
        if let Some(stem) = br_contracts::strip_suffix_ci(n, ".exe") {
            n = stem;
        }
        n.trim().to_string()
    }

    pub fn purge_site_host(arg: &str) -> String {
        let a = arg.trim();
        let candidate = if a.contains("://") {
            Some(a.to_string())
        } else if a.contains(['/', ':', '?', '#']) {
            Some(format!("http://{a}"))
        } else {
            None
        };
        if let Some(url) = candidate
            && let Some((_, rest)) = url.split_once("://")
        {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            let host_port = authority.rsplit('@').next().unwrap_or("");
            let host = if host_port.starts_with('[') {
                host_port
                    .find(']')
                    .map(|end| &host_port[..=end])
                    .unwrap_or(host_port)
            } else {
                host_port.split(':').next().unwrap_or("")
            };
            if !host.is_empty() {
                return host.to_string();
            }
        }
        a.to_string()
    }

    pub fn serve(&self, conn: PipeConnection, ct: &CancelToken) {
        let mut session = ClientSession::new(
            conn.kind,
            conn.peer.pid,
            conn.peer.image.unwrap_or_default(),
        );
        session.peer = Some(conn.stream.clone());
        if session.kind != PipeKind::Ui {
            session.created = self.d.agent.process_created(session.pid);
        }
        let _tickets_guard = SessionTicketsGuard {
            tickets: &self.describe_tickets,
            id: session.id,
        };
        let key = format!("{}|{}", session.pipe_label(), session.image);
        let audit_connect = |session: &ClientSession| {
            let merged = self.connect_audit.admit(&key, self.monotonic_now());
            if merged > 0 {
                self.audit(session, "connect", merged, "");
            }
        };
        let mut connect_audited = conn.kind != PipeKind::Mcp;
        if connect_audited {
            audit_connect(&session);
        }
        let stream = conn.stream;
        let mut reader = Some(PipeLineReader::new(stream.clone(), 8192));
        let mut pending_rx: Option<mpsc::Receiver<PendingRead>> = None;
        let from_ui = conn.kind == PipeKind::Ui;
        let max_line = move |start: &[u8]| {
            if from_ui {
                LineProtocol::MAX_UI_REQUEST_BYTES
            } else {
                LineProtocol::request_limit(start)
            }
        };

        while !ct.is_cancelled() && !stream.is_closed() {
            let idle_timeout = if conn.kind != PipeKind::Ui {
                let override_ms = self.idle_timeout_override_ms.load(Ordering::Acquire);
                if override_ms > 0 {
                    Some(Duration::from_millis(override_ms as u64))
                } else {
                    Some(Duration::from_secs(
                        self.settings().ipc.idle_timeout_s.max(1) as u64,
                    ))
                }
            } else {
                None
            };

            let read_res = if let Some(rx) = pending_rx.take() {
                match rx.recv() {
                    Ok((r, res)) => {
                        reader = Some(r);
                        res
                    }
                    Err(_) => return,
                }
            } else {
                reader
                    .as_mut()
                    .expect("reader present")
                    .read_line_with(max_line, idle_timeout, ct)
            };

            let line = match read_res {
                Ok(Some(l)) => l,
                Ok(None) => return,
                Err(LineError::TooLong(max)) => {
                    let _ = stream.write_line(
                        &Envelope::error(&format!("Line exceeds {max} bytes.")),
                        Some(Duration::from_secs(2)),
                        ct,
                    );
                    return;
                }
                Err(LineError::Io(_)) => return,
            };
            if !connect_audited && line.trim() != "tools" {
                audit_connect(&session);
                connect_audited = true;
            }

            let reply = if Self::is_long_running(conn.kind, &line) {
                let _busy = Self::holds_ui(&line).then(|| UiBusyGuard::new(self.d.agent.as_ref()));
                let req_cts = Arc::new(CancelSource::linked(ct));
                let req_ct = req_cts.token();
                let mut bg_reader = reader.take().expect("reader present");
                let (tx, rx) = mpsc::sync_channel(1);
                let ct_bg = ct.clone();
                let req_cts_bg = req_cts.clone();
                let done = Arc::new(AtomicBool::new(false));
                let done_bg = done.clone();
                let stream_bg = stream.clone();
                let _ = thread::Builder::new()
                    .name("BetterRecall.PipeLongRead".to_string())
                    .spawn(move || {
                        let res = bg_reader.read_line_with(max_line, None, &ct_bg);
                        let eof_or_err = matches!(&res, Ok(None) | Err(_));
                        if eof_or_err {
                            req_cts_bg.cancel();
                        } else {
                            while !done_bg.load(Ordering::Acquire) && !req_cts_bg.is_cancelled() {
                                if stream_bg.peer_gone() {
                                    req_cts_bg.cancel();
                                    break;
                                }
                                thread::sleep(Duration::from_millis(100));
                            }
                        }
                        let _ = tx.send((bg_reader, res));
                    });
                pending_rx = Some(rx);
                let _done = SetOnDrop(done);

                let r = self.handle(&mut session, &line, &req_ct);
                if let Some(producer) = r.stream {
                    if !Self::run_stream(&stream, producer, &req_ct, &req_cts) {
                        return;
                    }
                    continue;
                }
                r
            } else {
                self.handle(&mut session, &line, ct)
            };

            if reply.subscribe != Subscription::None {
                if reply.subscribe == Subscription::Gate {
                    let caller = session.gate_sub_caller.take().unwrap_or_default();
                    self.stream_gate(&stream, caller, ct);
                } else {
                    let reader = session.read_sub.take();
                    self.stream_subscription(&stream, reply.subscribe, &reply.line, ct, conn.kind, reader);
                }
                return;
            }
            let mut reply = reply;
            let written = stream.write_line(&reply.line, None, ct);
            reply.line.zeroize();
            if written.is_err() {
                return;
            }
            if reply.close {
                return;
            }
        }
    }

    pub fn run_stream(
        stream: &PipeStream,
        producer: StreamProducer,
        ct: &CancelToken,
        cancel: &CancelSource,
    ) -> bool {
        let (tx, rx) = mpsc::channel::<String>();
        let handle = thread::Builder::new()
            .name("BetterRecall.StreamProducer".to_string())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut emit = |l: String| {
                        let _ = tx.send(l);
                    };
                    producer(&mut emit);
                }));
                if res.is_err() {
                    Log::error("stream producer failed");
                    let _ = tx.send(Envelope::error(Self::ERR_INTERNAL));
                }
            });

        let mut ok = true;
        for line in rx {
            if ct.is_cancelled() || stream.write_line(&line, None, ct).is_err() {
                ok = false;
                cancel.cancel();
                break;
            }
        }
        if let Ok(h) = handle {
            let _ = h.join();
        }
        ok
    }

    pub fn holds_ui(line: &str) -> bool {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let verb = parts.first().map(|v| v.to_ascii_lowercase()).unwrap_or_default();
        !matches!(verb.as_str(), "models" | "update" | "bench" | "confirm-presence")
    }

    pub fn is_long_running(kind: PipeKind, line: &str) -> bool {
        if kind != PipeKind::Ui {
            return false;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.first().is_some_and(|v| v.eq_ignore_ascii_case("confirm-presence")) {
            return true;
        }
        if parts.len() >= 2 && (parts[0].eq_ignore_ascii_case("export") || parts[0].eq_ignore_ascii_case("backup")) {
            return true;
        }
        if parts.len() >= 3
            && parts[0].eq_ignore_ascii_case("replay")
            && parts[1].eq_ignore_ascii_case("export")
        {
            return true;
        }
        if parts.len() >= 2
            && parts[0].eq_ignore_ascii_case("chat")
            && matches!(
                parts[1].to_ascii_lowercase().as_str(),
                "send" | "approve" | "deny"
            )
        {
            return true;
        }
        if parts.len() >= 2 && parts[0].eq_ignore_ascii_case("search") {
            return true;
        }
        if parts.len() >= 3
            && parts[0].eq_ignore_ascii_case("ai")
            && parts[1].eq_ignore_ascii_case("ruleassist-send")
        {
            return true;
        }
        if parts.len() == 3
            && parts[0].eq_ignore_ascii_case("describe")
            && parts[1].eq_ignore_ascii_case("send")
        {
            return true;
        }
        if parts.len() >= 2
            && parts[0].eq_ignore_ascii_case("models")
            && parts[1].eq_ignore_ascii_case("download")
        {
            return true;
        }
        if parts.len() >= 2
            && parts[0].eq_ignore_ascii_case("update")
            && (parts[1].eq_ignore_ascii_case("download") || parts[1].eq_ignore_ascii_case("check"))
        {
            return true;
        }
        parts.len() == 2
            && parts[0].eq_ignore_ascii_case("bench")
            && parts[1].eq_ignore_ascii_case("full")
    }

    fn stream_subscription(
        &self,
        stream: &PipeStream,
        sub: Subscription,
        ack: &str,
        ct: &CancelToken,
        kind: PipeKind,
        reader: Option<ReadSubject>,
    ) {
        // PRIVACY: a capture stream ends as soon as its approval does.
        let may_read = {
            let (access, settings) = (self.read_access.clone(), self.d.settings.clone());
            move || reader.as_ref().is_none_or(|r| reads::may_read(&access, &settings, r))
        };
        let _ui_stream = (kind == PipeKind::Ui && sub == Subscription::Status)
            .then(|| UiStreamGuard::new(&self.ui_status_streams, self.d.agent.as_ref()));
        let (tx, rx) = mpsc::sync_channel::<String>(64);
        let cts = Arc::new(CancelSource::linked(ct));
        let sub_ct = cts.token();

        let tx_push = tx.clone();
        let cts_push = cts.clone();
        let push = Arc::new(move |line: String| {
            if tx_push.try_send(line).is_err() && !cts_push.is_cancelled() {
                Log::info("subscriber too slow, disconnected");
                cts_push.cancel();
            }
        });

        let mut guards = Vec::new();
        let last_sent = Arc::new(Mutex::new(Option::<String>::None));

        if sub == Subscription::Status {
            let push_s = push.clone();
            let last_s = last_sent.clone();
            let d_settings = self.d.settings.clone();
            let d_agent = self.d.agent.clone();
            let d_store = self.d.store.clone();
            let d_keys = self.d.keys.clone();
            let d_pw = self.d.password.clone();
            guards.push(self.d.agent.on_status_changed(Arc::new(move |st| {
                let shaped = status_for_parts(
                    kind,
                    st.clone(),
                    &d_settings.current(),
                    d_agent.as_ref(),
                    &d_store,
                    d_keys.as_ref(),
                    d_pw.as_deref(),
                );
                let Ok(line) = Envelope::ok(&shaped) else {
                    return;
                };
                let locked = lock_error_parts(
                    kind,
                    &d_settings.current(),
                    d_agent.as_ref(),
                    &d_store,
                    d_keys.as_ref(),
                )
                .is_some();
                if kind != PipeKind::Ui && locked {
                    let prev = last_s.lock().unwrap_or_else(|e| e.into_inner());
                    if prev.as_deref() == Some(line.as_str()) {
                        return;
                    }
                }
                *last_s.lock().unwrap_or_else(|e| e.into_inner()) = Some(line.clone());
                push_s(line);
            })));
        } else {
            let push_c = push.clone();
            let d_settings = self.d.settings.clone();
            let d_agent = self.d.agent.clone();
            let d_store = self.d.store.clone();
            let d_keys = self.d.keys.clone();
            let may_read = may_read.clone();
            guards.push(
                self.d
                    .agent
                    .on_capture_stored(Arc::new(move |m: &CaptureMeta| {
                        if !may_read() {
                            return;
                        }
                        if lock_error_parts(
                            kind,
                            &d_settings.current(),
                            d_agent.as_ref(),
                            &d_store,
                            d_keys.as_ref(),
                        )
                        .is_some()
                        {
                            return;
                        }
                        let ev = CaptureEvent {
                            id: m.id.clone(),
                            ts: m.ts,
                            kind: m.kind,
                            app: m.app.clone(),
                        };
                        if let Ok(line) = Envelope::ok(&ev) {
                            push_c(line);
                        }
                    })),
            );
        }

        let removed_events = sub == Subscription::Captures || kind == PipeKind::Ui;
        if removed_events {
            let push_r = push.clone();
            let d_settings = self.d.settings.clone();
            let d_agent = self.d.agent.clone();
            let d_store = self.d.store.clone();
            let d_keys = self.d.keys.clone();
            let may_read = may_read.clone();
            let id = self.next_removed_id.fetch_add(1, Ordering::Relaxed);
            self.removed_listeners
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((
                    id,
                    Arc::new(move |n: &PurgeNotice| {
                        let s = d_settings.current();
                        let blocked = if n.reason == "all" {
                            !unlocked_for(kind, &s, d_agent.as_ref())
                        } else {
                            lock_error_parts(kind, &s, d_agent.as_ref(), &d_store, d_keys.as_ref())
                                .is_some()
                        };
                        if blocked || !may_read() {
                            return;
                        }
                        if let Ok(line) = Envelope::ok(&Self::removed_event_for(n)) {
                            push_r(line);
                        }
                    }),
                ));
            let list = self.removed_listeners.clone();
            guards.push(ListenerGuard::new(move || {
                list.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|(lid, _)| *lid != id);
            }));
        }

        if stream.write_line(ack, None, ct).is_err() {
            drop(guards);
            return;
        }

        let drain_handle = cancel_on_close(stream, &cts);

        let mut last_status = Instant::now();
        while !sub_ct.is_cancelled() && may_read() {
            let hb = Duration::from_millis(
                self.status_heartbeat_ms.load(Ordering::Acquire).max(10) as u64,
            );
            let wait = if sub == Subscription::Status {
                let rem = hb.saturating_sub(last_status.elapsed());
                let min_step = (hb / 60).max(Duration::from_millis(10));
                rem.max(min_step).min(Duration::from_millis(100))
            } else {
                Duration::from_millis(100)
            };

            let msg = match rx.recv_timeout(wait) {
                Ok(m) => Some(m),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if sub == Subscription::Status && last_status.elapsed() >= hb {
                        let st = self.status_for(kind, self.d.agent.get_status());
                        Envelope::ok(&st).ok()
                    } else {
                        continue;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };

            if sub_ct.is_cancelled() || !may_read() {
                break;
            }
            if let Some(m) = msg {
                if sub == Subscription::Status {
                    last_status = Instant::now();
                }
                if stream.write_line(&m, None, &sub_ct).is_err() {
                    break;
                }
            }
        }

        drop(guards);
        cts.cancel();
        if let Ok(h) = drain_handle {
            let _ = h.join();
        }
    }

    // LOCK: work counts itself first and then looks at the hold, and an urgent update sets the hold first and then looks at the count, so one of the two always sees the other.
    pub fn handle(&self, session: &mut ClientSession, line: &str, ct: &CancelToken) -> Reply {
        let work = Self::is_work(line).then(|| ActiveExportGuard::acquire(&self.active_work));
        let _pass = match work.as_ref().map(|_| self.enter_work()).transpose() {
            Ok(pass) => pass,
            Err(e) => return Reply::err(e),
        };
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.dispatch(session, line, ct)
        })) {
            Ok(r) if session.kind != PipeKind::Ui => self.why_not_open(&r).map_or(r, Reply::err),
            Ok(r) => r,
            Err(_) => {
                Log::error("command failed (panic)");
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    fn why_not_open(&self, r: &Reply) -> Option<&'static str> {
        if r.is_ok() || r.line != Reply::err(Self::ERR_NOT_OPEN).line {
            return None;
        }
        let st = self.d.agent.get_status();
        if st.pause_reason.as_deref() != Some(br_contracts::PAUSE_HISTORY_NEWER) {
            return None;
        }
        Some(if st.pause_detail.as_deref() == Some(br_contracts::HISTORY_UNREADABLE) {
            Self::ERR_HISTORY_UNREADABLE
        } else {
            Self::ERR_HISTORY_NEWER
        })
    }

    fn allowed(kind: PipeKind, verb: &str) -> bool {
        match kind {
            PipeKind::Mcp => Self::MCP_VERBS.contains(&verb),
            PipeKind::Public => Self::PUBLIC_VERBS.contains(&verb),
            PipeKind::Ui => {
                Self::PUBLIC_VERBS.contains(&verb) || Self::UI_ONLY_VERBS.contains(&verb)
            }
        }
    }

    fn dispatch(&self, s: &mut ClientSession, line: &str, ct: &CancelToken) -> Reply {
        let (verb_raw, rest) = split_verb(line);
        let verb = verb_raw.to_ascii_lowercase();
        if !Self::allowed(s.kind, &verb) {
            return Reply::err(&format!("Unknown command '{verb_raw}'."));
        }
        if s.kind == PipeKind::Ui {
            self.d.agent.ui_client_seen(s.pid);
        }
        s.gate_locks = self.d.agent.read_gate_locks();
        let args: Vec<&str> = rest.split_whitespace().collect();
        match verb.as_str() {
            "ping" => Reply::ok(CoreJson::to_string(&PongData { pong: true }).unwrap()),
            "version" => Reply::ok(
                CoreJson::to_string(&VersionReply {
                    app: Self::APP_VERSION.to_string(),
                    protocol: Self::PROTOCOL,
                })
                .unwrap(),
            ),
            "help" => Reply::ok(
                CoreJson::to_string(&HelpData {
                    verbs: self.help_verbs(s.kind),
                })
                .unwrap(),
            ),
            "status" => {
                if let Some(off) = self.mcp_switch_error(s, "recall_status") {
                    return off;
                }
                if s.http {
                    self.audit(s, "status", 1, "");
                }
                Reply::ok(
                    CoreJson::to_string(&self.status_for(s.kind, self.d.agent.get_status()))
                        .unwrap(),
                )
            }
            "search" => {
                if let Some(off) = self.mcp_switch_error(s, "search_history") {
                    return off;
                }
                self.search(s, rest, ct)
            }
            "latest" => {
                if let Some(off) = self.mcp_switch_error(s, "search_history") {
                    return off;
                }
                self.latest(s, &args, ct)
            }
            "get" => {
                if let Some(off) = self.mcp_switch_error(s, "get_capture") {
                    return off;
                }
                self.get_capture(s, &args, ct)
            }
            "tools" => self.mcp_tools_verb(rest),
            "client" => self.mcp_client_verb(s, rest),
            "tool" => self.mcp_tool_verb(s, rest, ct),
            "thumb" => self.thumb(s, &args, ct),
            "subscribe" => self.subscribe(s, &args, ct),
            "pause" => self.pause(s, &args),
            "gpu" => self.gpu_verb(s, &args),
            "resume" => {
                if self.control_off(s) {
                    return Reply::err(Self::ERR_CONTROL_OFF);
                }
                if !args.is_empty() {
                    return Reply::err("Usage: resume");
                }
                self.d.agent.resume(if s.kind == PipeKind::Ui {
                    "user"
                } else {
                    "ipc"
                });
                if self.d.agent.is_panic_paused() {
                    return Reply::err(Self::ERR_RESUME_LOCKED);
                }
                Reply::ok("null".to_string())
            }
            "purge" => self.purge(s, &args, raw_rest(line), ct),
            "unlock" => self.unlock(s, raw_rest(line), ct),
            "lock" => {
                self.lock_now();
                Reply::ok("null".to_string())
            }
            "presence" => match args.as_slice() {
                [p] if ["foreground", "background", "activity"]
                    .contains(&p.to_ascii_lowercase().as_str()) =>
                {
                    self.d.agent.note_ui_pid(s.pid);
                    self.d.agent.ui_presence(&p.to_ascii_lowercase());
                    Reply::ok("null".to_string())
                }
                _ => Reply::err(Self::USAGE_PRESENCE),
            },
            "hello-owner" => match args.as_slice() {
                [h] => match h.parse::<isize>() {
                    Ok(hwnd) if hwnd != 0 => {
                        self.d.agent.set_hello_owner(hwnd, s.pid);
                        Reply::ok("null".to_string())
                    }
                    _ => Reply::err(Self::USAGE_HELLO_OWNER),
                },
                _ => Reply::err(Self::USAGE_HELLO_OWNER),
            },
            "confirm-presence" => self.confirm_presence_verb(s, raw_rest(line), ct),
            "consent" => self.consent_verb(s),
            "panic" => {
                self.end_all_bypass();
                self.d.agent.panic();
                self.pipe_lock_epoch.fetch_add(1, Ordering::AcqRel);
                self.gate_sub_epoch.fetch_add(1, Ordering::AcqRel);
                self.mcp_gate.clear_temporary();
                self.gate_callers.clear();
                self.read_access.clear_temporary();
                Reply::ok("null".to_string())
            }
            "bench" => self.bench(s, &args, rest, ct),
            "settings" => self.settings_verb(s, rest),
            "performance" => self.performance_verb(&args),
            "embed-words" => self.embed_words_verb(s, raw_rest(line), ct),
            "timeline" => self.timeline(s, &args),
            "pauses" => self.pauses(s, &args, ct),
            "keyframe" => self.keyframe(s, &args),
            "info" => self.capture_info(s, &args),
            "replay" => self.replay(s, rest, ct),
            "audit" => self.audit_verb(s, &args),
            "facets" => self.facets(s, &args),
            "history" => self.history(s, rest),
            "password" => self.password_verb(s, raw_rest(line), ct),
            "passphrase" => self.passphrase_verb(s, raw_rest(line)),
            "recovery" => self.recovery_verb(s, raw_rest(line)),
            "notice" => self.notice_verb(&args),
            "capture" => self.capture_verb(&args),
            "ocr" => self.ocr_verb(&args),
            "reindex" => self.reindex_verb(&args),
            "embedding-switch-estimate" => {
                self.embedding_switch_estimate_verb(&args)
            }
            "ai" => self.ai_verb(s, raw_rest(line), ct),
            "integrations" => self.integrations_verb(s, raw_rest(line)),
            "describe" => self.describe(s, &args, ct),
            "export" => self.export(s, rest, ct),
            "logs-export" => self.logs_export(rest),
            "chat" => self.chat_verb(s, rest, ct),
            "models" => self.models_verb(&args, ct),
            "update" => self.update_verb(&args, ct),
            "os-integrity" => self.os_integrity_verb(s, &args, ct),
            "mcp-approvals" => self.mcp_approvals_verb(s, raw_rest(line)),
            "program-ask" => self.program_ask_verb(s, raw_rest(line)),
            "read-access" => self.read_access_verb(s, raw_rest(line)),
            "backup" => self.backup_verb(s, raw_rest(line), ct),
            "bypass" => self.bypass_verb(s, raw_rest(line)),
            "gate" => self.gate_verb(s, rest, raw_rest(line), ct),
            _ => Reply::err(&format!("Unknown command '{verb_raw}'.")),
        }
    }

    pub fn help_verbs(&self, kind: PipeKind) -> Vec<String> {
        if kind == PipeKind::Mcp {
            return Self::MCP_VERBS.iter().map(|s| (*s).to_string()).collect();
        }
        let mut list: Vec<String> = ["ping", "version", "help", "status", "search", "latest", "get"]
            .into_iter()
            .map(String::from)
            .collect();
        let ipc = self.settings().ipc;
        let ui = kind == PipeKind::Ui;
        if ui || ipc.allow_thumbnails {
            list.push("thumb".to_string());
        }
        list.push("subscribe".to_string());
        if ui || ipc.allow_control {
            list.push("pause".to_string());
            list.push("resume".to_string());
        }
        if ui || (ipc.allow_control && ipc.allow_purge) {
            list.push("purge".to_string());
        }
        for v in ["gpu", "lock", "replay", "pauses"] {
            list.push(v.to_string());
        }
        if ui || (self.settings().gate.enabled && self.settings().gate.allow_outside_trigger) {
            list.push("gate".to_string());
        }
        if ui {
            for v in Self::UI_ONLY_VERBS {
                list.push(v.to_string());
                if v == "bench" {
                    list.push("bench full".to_string());
                    list.push("bench last".to_string());
                }
            }
        }
        list
    }

    pub fn ui_unlocked(&self) -> bool {
        self.d.agent.is_unlocked()
    }

    pub fn is_locked(&self, kind: PipeKind) -> bool {
        self.lock_error(kind).is_some()
    }

    fn lock_error_for(&self, s: &ClientSession) -> Option<&'static str> {
        // LOCK: only an in-process Recall Gate session whose rule runs while locked passes an automatic relock; user Lock still blocks.
        if s.relock_ok && s.kind == PipeKind::Public {
            return lock_error_parts_relock(
                PipeKind::Public,
                &self.settings(),
                self.d.agent.as_ref(),
                &self.d.store,
                self.d.keys.as_ref(),
                true,
            );
        }
        self.lock_error(s.kind)
    }

    pub fn lock_error(&self, kind: PipeKind) -> Option<&'static str> {
        lock_error_parts(
            kind,
            &self.settings(),
            self.d.agent.as_ref(),
            &self.d.store,
            self.d.keys.as_ref(),
        )
    }

    pub fn status_for(&self, kind: PipeKind, st: AgentStatus) -> AgentStatus {
        status_for_parts(
            kind,
            st,
            &self.settings(),
            self.d.agent.as_ref(),
            &self.d.store,
            self.d.keys.as_ref(),
            self.d.password.as_deref(),
        )
    }

    fn key_needs_passphrase(&self) -> bool {
        self.d.keys.needs_passphrase()
    }

    fn not_open_error(&self) -> &'static str {
        if self.key_needs_passphrase() {
            Self::ERR_LOCKED
        } else {
            Self::ERR_NOT_OPEN
        }
    }

    fn password_is_set(&self) -> bool {
        self.d.password.as_ref().is_some_and(|p| p.is_set())
    }

    fn uses_password(&self) -> bool {
        self.settings().security.unlock_method == "password"
    }

    fn hello_missing(&self) -> bool {
        !self.d.keys.hello_available() && self.d.keys.hello_checked()
    }

    fn no_unlock_path(&self) -> bool {
        br_contracts::developer::effective_require_unlock(&self.settings())
            && self.hello_missing()
            && (!self.uses_password() || !self.d.password.as_ref().is_some_and(|p| p.is_set()))
    }

    // PRIVACY: describe and Rule Assist take this token before their lock and AI checks, so a lock, panic or AI off that follows always stops the upload.
    fn ai_request(&self, ct: &CancelToken) -> CancelSource {
        let stop = self
            .ai_cts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .token();
        CancelSource::linked2(ct, &stop)
    }

    fn lock_token(&self, kind: PipeKind) -> CancelToken {
        if self.is_locked(kind) {
            return CancelToken::cancelled();
        }
        let guard = self.lock_cts.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_locked(kind) {
            CancelToken::cancelled()
        } else {
            guard.token()
        }
    }

    // PRIVACY: locking cancels in-flight pipe reads, invalidates all cloud describe tickets, and clears temporary MCP and outside-caller grants.
    // LOCK: bump pipe_lock_epoch and describe_epoch so any concurrent check-then-use across unlock/approval fails closed.
    fn lock_now(&self) {
        self.d.agent.lock();
        self.unlocked_with_recovery.store(false, Ordering::Release);
        *self.leave_passphrase.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.pipe_lock_epoch.fetch_add(1, Ordering::AcqRel);
        cancel_lock_cts(&self.lock_cts);
        cancel_lock_cts(&self.ai_cts);
        clear_describe_tickets(&self.describe_tickets, &self.describe_epoch);
        self.mcp_gate.clear_temporary();
        self.gate_callers.clear();
        self.read_access.clear_temporary();
    }

    pub const USAGE_GATE_PUBLIC: &'static str =
        "Usage: gate run <rule> [json] | gate emit <message> [json] | gate subscribe | gate status | gate list | gate history <rule>";

    fn note_outside_call(&self, s: &ClientSession, verb: &str, result: &str) {
        self.gate_callers.record(OutsideCall {
            ts: self.now().to_rfc3339(),
            caller: s.image.clone(),
            verb: verb.to_string(),
            result: result.to_string(),
        });
    }

    fn check_outside_caller_info(
        &self,
        s: &ClientSession,
        verb: &str,
    ) -> Result<(String, McpClientInfo, bool, Option<ProgramId>), Reply> {
        // PRIVACY: outside Recall Gate callers must be pinned in gate.outsideClients (SHA-256 or signer); empty list means nobody.
        // PRIVACY: identity is bound to the process that connected; a reused PID or another image is refused.
        let caller = self.d.agent.gate_caller(s.pid, s.created, &s.image);
        let who = ProgramId::caller(&caller);
        let OutsideCaller { info, once_key, .. } = caller;
        let st = self.settings();
        if self.is_blocked(who.as_ref()) {
            self.audit(s, &format!("{verb} refused blocked"), 0, "");
            self.note_outside_call(s, verb, "blocked");
            return Err(Reply::err("This program is not allowed to use Recall Gate."));
        }
        let by = self.d.settings.bypass().covers(who.as_ref(), &AskKind::RecallGate);
        let (verdict, prompt) = self.gate_callers.check(
            &info,
            &s.image,
            once_key.as_deref(),
            &st.gate.outside_clients,
            &st.gate.outside_blocked,
            by.is_some(),
        );
        let signer = signer_label(&info);
        let verb_with_signer = format!("{verb} [{signer}]");
        let verb_ref = verb_with_signer.as_str();
        match verdict {
            CallerVerdict::Allowed => Ok((verb_with_signer, info, false, who)),
            CallerVerdict::Bypassed => {
                self.audit(s, &format!("{verb_ref} bypass {} ({})", by.unwrap_or_default(), info.label()), 1, "");
                Ok((verb_with_signer, info, true, who))
            }
            CallerVerdict::Blocked => {
                self.audit(s, &format!("{verb_ref} refused blocked"), 0, "");
                self.note_outside_call(s, verb_ref, "blocked");
                Err(Reply::err("This program is not allowed to use Recall Gate."))
            }
            CallerVerdict::Unidentified => {
                self.audit(s, &format!("{verb_ref} refused unidentified"), 0, "");
                self.note_outside_call(s, verb_ref, "unidentified");
                Err(Reply::err("BetterRecall could not identify this program."))
            }
            CallerVerdict::Prompted => {
                self.audit(s, &format!("{verb_ref} refused not allowed"), 0, "");
                self.note_outside_call(s, verb_ref, "asked");
                if let Some(p) = prompt {
                    self.gate_callers.set_program(&p.id, who);
                    if let Some(skipped) = self.gate_callers.toast_allowed() {
                        let display = if skipped > 0 {
                            format!("{} (and {skipped} other requests)", p.display)
                        } else {
                            p.display.clone()
                        };
                        self.d.agent.gate_caller_prompt(&p.id, &display, p.script_host);
                    } else {
                        self.d.agent.on_warnings_changed();
                    }
                }
                Err(Reply::err(
                    "This program is not on the Recall Gate allow-list. BetterRecall asked you to allow it.",
                ))
            }
        }
    }

    fn after_settings_change(
        &self,
        session: &ClientSession,
        current: &Settings,
        s: &Settings,
        weakened: &[&'static str],
    ) {
        if weakened.contains(&br_contracts::UNLOCK_METHOD) {
            self.audit(session, "settings unlock method", 1, "");
            if let Some(ref home) = self.d.home
                && let Err(e) = crate::privacy_log::append(
                    home,
                    self.now(),
                    "unlock_method_changed",
                    &[br_contracts::UNLOCK_METHOD],
                )
            {
                Log::warn_err("privacy.log append failed", &e.to_string());
            }
            self.d.agent.notify_privacy("BetterRecall privacy changed", "The unlock method was changed.");
            self.confirm_guarded(s, &[br_contracts::UNLOCK_METHOD]);
        }
        let weakened: Vec<&'static str> =
            weakened.iter().copied().filter(|&k| k != br_contracts::UNLOCK_METHOD).collect();
        if !weakened.is_empty() {
            let keys_str = weakened.join(", ");
            self.audit(
                session,
                &format!("settings privacy {keys_str}"),
                weakened.len() as i32,
                "",
            );
            if let Some(ref home) = self.d.home
                && let Err(e) =
                    crate::privacy_log::append(home, self.now(), "settings_weakened", &weakened)
            {
                Log::warn_err("privacy.log append failed", &e.to_string());
            }
            self.d.agent.notify_privacy(
                "BetterRecall privacy changed",
                &format!("Privacy protection was lowered: {}", br_contracts::guarded_key_names(&weakened)),
            );
            self.confirm_guarded(s, &weakened);
        }
        // LOCK: the vault gate can be held across TPM calls, so the re-wrap runs off the pipe thread.
        if current.security.key_protection != s.security.key_protection {
            let keys = self.d.keys.clone();
            if std::thread::Builder::new()
                .name("BetterRecall.KeyRewrap".to_string())
                .spawn(move || keys.migrate_approved())
                .is_err()
            {
                self.d.keys.migrate_approved();
            }
        }
    }

    fn confirm_guarded(&self, s: &Settings, weakened: &[&'static str]) {
        let Some(ref home) = self.d.home else {
            return;
        };
        let db = (self.d.store)();
        if let Err(e) = crate::settings_guard::SettingsGuard::confirm(
            home,
            &self.d.keys,
            db.as_deref(),
            s,
            weakened,
        ) {
            self.d.settings.approve_weaker(weakened);
            if !self.d.keys.key_loaded() {
                Log::info("settings-guard: key not loaded, approved change recorded later");
                return;
            }
            Log::warn_err("settings-guard write failed", &e);
            self.d.agent.notify_privacy(
                "BetterRecall privacy changed",
                "This change is active, but its signed copy could not be saved. BetterRecall may undo it at the next start. Check for free disk space, then change the setting again.",
            );
        }
    }

    fn gate_caller_answer(&self, s: &ClientSession, rest: &str) -> Reply {
        let (id, ans) = split_verb(rest);
        let Some(answer) = CallerAnswer::parse(ans.trim()) else {
            return Reply::err("Usage: gate caller <id> allow|once|deny|never");
        };
        // PRIVACY: every lasting grant needs Windows Hello or the password.
        if matches!(answer, CallerAnswer::Allow)
            && let Some(err) = self.identity_error("gate.outsideClients")
        {
            return Reply::err(&err);
        }
        let asked = self.gate_callers.pending().into_iter().find(|p| p.id == id);
        let Some(effect) = self.gate_callers.answer(id, answer) else {
            return Reply::err("That request is gone or cannot be pinned.");
        };
        if matches!(answer, CallerAnswer::Allow | CallerAnswer::AllowOnce)
            && let Some(p) = asked
        {
            self.d.settings.bypass().note_approved(p.who.as_ref(), &p.display, AskKind::RecallGate);
        }
        let st = self.settings();
        let root = match effect {
            AnswerEffect::None => {
                self.audit(s, &format!("gate caller {}", ans.trim()), 1, "");
                return Reply::ok("{}".to_string());
            }
            AnswerEffect::Pin(key) => {
                let mut list = st.gate.outside_clients.clone();
                if !list.contains(&key) {
                    list.push(key);
                }
                serde_json::json!({ "gate": { "outsideClients": list } })
            }
            AnswerEffect::Block(key) => {
                let mut list = st.gate.outside_blocked.clone();
                if !list.contains(&key) {
                    list.push(key);
                }
                serde_json::json!({ "gate": { "outsideBlocked": list } })
            }
        };
        let (current, merged) = match self.d.settings.preview_update(&root) {
            Ok(pair) => pair,
            Err(err) => return Reply::err(&err),
        };
        let weakened = br_contracts::weakened_keys(&current, &merged);
        if let Some(err) = self.d.settings.try_update(&root) {
            return Reply::err(&err);
        }
        self.audit(s, &format!("gate caller {}", ans.trim()), 1, "");
        let now = self.settings();
        self.after_settings_change(s, &current, &now, &weakened);
        Reply::ok("{}".to_string())
    }

    fn audit(&self, s: &ClientSession, verb: &str, count: i32, sha: &str) {
        if let Some(st) = (self.d.store)()
            && let Err(e) = st.append_audit(&AuditEntry {
                ts: self.now(),
                pipe: s.pipe_label().to_string(),
                client_pid: s.pid,
                client_image: s.image.clone(),
                verb: verb.to_string(),
                result_count: count,
                query_sha256: sha.to_string(),
            })
        {
            Log::warn_err("audit append failed", &e.to_string());
        }
    }

    pub fn sha256_hex(text: &str) -> String {
        hex_lower(&Sha256::digest(text.as_bytes()))
    }

    pub fn query_hash(&self, q: &str) -> String {
        if !self.d.keys.key_loaded() {
            return Self::sha256_hex(q);
        }
        let Ok(mut key) = self.d.keys.derive("betterrecall-audit-query") else {
            return String::new();
        };
        // PRIVACY: hash search queries with a keyed HMAC derived from the data key and zeroize the derived key immediately.
        let mac = win32::hmac_sha256(&key, q.as_bytes());
        key.zeroize();
        hex_lower(&mac)
    }

    fn max_response_bytes(&self, k: PipeKind) -> usize {
        if k == PipeKind::Ui {
            Self::UI_MAX_RESPONSE_BYTES
        } else {
            self.settings().ipc.max_response_bytes.max(0) as usize
        }
    }

    fn subscribe(&self, s: &mut ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        if args.is_empty() {
            return Reply {
                line: Envelope::ok(&SubscribedStatus { subscribed: true }).unwrap(),
                subscribe: Subscription::Status,
                close: false,
                stream: None,
            };
        }
        if args.len() == 1 && args[0].eq_ignore_ascii_case("captures") {
            if let Some(locked) = self.lock_error_for(s) {
                return Reply::err(locked);
            }
            if let Some(no) = self.read_refused(s, "subscribe captures", ct) {
                return no;
            }
            if s.kind != PipeKind::Ui && !s.internal {
                s.read_sub = Some(self.read_subject(s));
            }
            self.audit(s, "subscribe captures", 0, "");
            return Reply {
                line: Envelope::ok(&SubscribedCaptures {
                    subscribed: "captures".to_string(),
                })
                .unwrap(),
                subscribe: Subscription::Captures,
                close: false,
                stream: None,
            };
        }
        Reply::err(Self::USAGE_SUBSCRIBE)
    }

    fn control_off(&self, s: &ClientSession) -> bool {
        s.kind == PipeKind::Public && !s.own_rule && !self.settings().ipc.allow_control
    }

    fn pause(&self, s: &ClientSession, args: &[&str]) -> Reply {
        if self.control_off(s) {
            return Reply::err(Self::ERR_CONTROL_OFF);
        }
        if args.len() > 1 {
            return Reply::err(Self::USAGE_PAUSE);
        }
        let mut duration = None;
        if args.len() == 1 {
            if !args[0].bytes().all(|b| b.is_ascii_digit()) {
                return Reply::err(Self::USAGE_PAUSE);
            }
            let Ok(sec) = args[0].parse::<i64>() else {
                return Reply::err(Self::USAGE_PAUSE);
            };
            let max = if s.kind == PipeKind::Ui {
                604_800i64
            } else {
                self.settings().ipc.max_pause_s as i64
            };
            if sec < 1 || sec > max {
                return Reply::err("Invalid seconds.");
            }
            duration = Some(Duration::from_secs(sec as u64));
        }
        self.d.agent.pause(
            duration,
            if s.kind == PipeKind::Ui {
                "user"
            } else {
                "ipc"
            },
        );
        Reply::ok("null".to_string())
    }

    fn gpu_verb(&self, s: &ClientSession, args: &[&str]) -> Reply {
        let control_off = self.control_off(s);
        match args {
            [] => {}
            [y, sec, name @ ..] if y.eq_ignore_ascii_case("yield") => {
                if control_off {
                    return Reply::err(Self::ERR_CONTROL_OFF);
                }
                let secs = if sec.bytes().all(|b| b.is_ascii_digit()) {
                    sec.parse::<u64>().ok().filter(|v| (1..=86_400).contains(v))
                } else {
                    None
                };
                let Some(secs) = secs else {
                    return Reply::err("Invalid seconds.");
                };
                let name = name.join(" ");
                if name.chars().count() > 64 || name.chars().any(char::is_control) {
                    return Reply::err(Self::USAGE_GPU);
                }
                let by = if name.is_empty() {
                    "IPC client".to_string()
                } else {
                    name
                };
                self.d.agent.gpu_request(Some(secs), &by);
                self.audit(s, "gpu yield", 0, "");
            }
            [r] if r.eq_ignore_ascii_case("release") => {
                if control_off {
                    return Reply::err(Self::ERR_CONTROL_OFF);
                }
                self.d.agent.gpu_request(None, "");
            }
            _ => return Reply::err(Self::USAGE_GPU),
        }
        let st = self.d.agent.get_status().gpu_yield;
        let reply = GpuReply {
            yielding: st.is_some(),
            mode: self.settings().governance.gpu_yield,
            programs: st.as_ref().map(|g| g.programs.clone()).unwrap_or_default(),
            requested_until: st.and_then(|g| g.requested_until),
        };
        Reply::ok(CoreJson::to_string(&reply).unwrap())
    }

    fn os_integrity_verb(&self, s: &ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        let sub = args
            .first()
            .map(|a| a.to_ascii_lowercase())
            .unwrap_or_default();
        let mutating = matches!(sub.as_str(), "ignore" | "unignore" | "ignore-all");
        if mutating && let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let agent = &self.d.agent;
        let res = match (sub.as_str(), args.len()) {
            ("", 0) => agent.os_integrity_state(),
            ("run", 1) => agent.os_integrity_run(ct),
            ("ignore", 3) => agent.os_integrity_ignore(args[1], args[2], true),
            ("unignore", 3) => agent.os_integrity_ignore(args[1], args[2], false),
            ("ignore-all", 1) => agent.os_integrity_ignore_all(),
            _ => return Reply::err(Self::USAGE_OS_INTEGRITY),
        };
        match res {
            Ok(st) => {
                if mutating {
                    self.audit(s, &format!("os-integrity {sub}"), 1, "");
                }
                Reply::ok(CoreJson::to_string(&st).unwrap())
            }
            Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
            Err(AgentError::NotSupported) => Reply::err("Not supported."),
            Err(e) => {
                Log::error_err("os-integrity failed", &e.to_string());
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    fn notice_verb(&self, args: &[&str]) -> Reply {
        if args.len() == 2 && args[0].eq_ignore_ascii_case("retry") && args[1] == "amd" {
            return match self.d.agent.retry_amd() {
                Ok(()) => {
                    self.d.agent.on_warnings_changed();
                    Reply::ok("null".to_string())
                }
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(_) => Reply::err("Not supported."),
            };
        }
        if args.len() != 2 || !args[0].eq_ignore_ascii_case("dismiss") {
            return Reply::err(Self::USAGE_NOTICE);
        }
        if args[1] == "key-protection-dpapi" {
            self.d.keys.dismiss_dpapi_fallback_notice();
            self.d.agent.on_warnings_changed();
        } else if matches!(args[1], "amd-off" | "amd-model") {
            self.d.agent.dismiss_amd_notice();
            self.d.agent.on_warnings_changed();
        } else if args[1] == "shortage" {
            self.d.agent.dismiss_shortage();
            self.d.agent.on_warnings_changed();
        } else if args[1] == "hardware-moved" {
            let patch = serde_json::json!({ "ui": { "hardwareNotice": "" } });
            if let Some(err) = self.d.settings.try_update(&patch) {
                return Reply::err(&err);
            }
            self.d.agent.on_warnings_changed();
        } else if args[1] == "privacy-restored" {
            self.d.agent.dismiss_privacy_restored_notice();
            self.d.agent.on_warnings_changed();
        } else if args[1] == BYPASS_REPLACED {
            let patch = serde_json::json!({ "ui": { "bypassNotice": false } });
            if let Some(err) = self.d.settings.try_update(&patch) {
                return Reply::err(&err);
            }
            self.d.agent.on_warnings_changed();
        }
        Reply::ok("null".to_string())
    }

    fn capture_verb(&self, args: &[&str]) -> Reply {
        if args.len() != 1 || !args[0].eq_ignore_ascii_case("recheck") {
            return Reply::err(Self::USAGE_CAPTURE);
        }
        match self.d.agent.capture_recheck() {
            Ok(r) => {
                self.d.agent.on_warnings_changed();
                Reply::ok(CoreJson::to_string(&r).unwrap())
            }
            Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
            Err(AgentError::NotSupported) => Reply::err("Not supported."),
            Err(e) => {
                Log::error_err("capture recheck failed", &e.to_string());
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    fn ocr_verb(&self, args: &[&str]) -> Reply {
        if args.len() != 1 || !args[0].eq_ignore_ascii_case("retry") {
            return Reply::err(Self::USAGE_OCR);
        }
        match self.d.agent.ocr_retry() {
            Ok(r) => {
                self.d.agent.on_warnings_changed();
                Reply::ok(CoreJson::to_string(&r).unwrap())
            }
            Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
            Err(AgentError::NotSupported) => Reply::err("Not supported."),
            Err(e) => {
                Log::error_err("ocr retry failed", &e.to_string());
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    fn reindex_verb(&self, args: &[&str]) -> Reply {
        if args.len() != 1 {
            return Reply::err(Self::USAGE_REINDEX);
        }
        let res = if args[0].eq_ignore_ascii_case("start") {
            self.d.agent.reindex_start()
        } else if args[0].eq_ignore_ascii_case("stop") {
            self.d.agent.reindex_stop()
        } else {
            return Reply::err(Self::USAGE_REINDEX);
        };
        match res {
            Ok(r) => Reply::ok(CoreJson::to_string(&r).unwrap()),
            Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
            Err(AgentError::NotSupported) => Reply::err("Not supported."),
            Err(e) => {
                Log::error_err("reindex verb failed", &e.to_string());
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    fn embedding_switch_estimate_verb(&self, args: &[&str]) -> Reply {
        if args.len() != 1 {
            return Reply::err("Usage: embedding-switch-estimate <family>");
        }
        match self.d.agent.embedding_switch_estimate(args[0]) {
            Ok(r) => Reply::ok(CoreJson::to_string(&r).unwrap()),
            Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
            Err(AgentError::NotSupported) => Reply::err("Not supported."),
            Err(e) => {
                Log::error_err("embedding-switch-estimate verb failed", &e.to_string());
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    fn integrations_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        let Some(home) = self.d.home.as_ref() else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let store = crate::integration_secrets::IntegrationSecrets::new(home);
        let (sub, tail) = split_verb(rest);
        match sub.to_ascii_lowercase().as_str() {
            "secrets" if tail.is_empty() => {
                Reply::ok(serde_json::json!({ "names": store.names() }).to_string())
            }
            "setsecret" => {
                let (name, value) = split_verb(tail);
                if !crate::integration_secrets::IntegrationSecrets::valid_name(name)
                    || !crate::integration_secrets::IntegrationSecrets::valid_value(value)
                {
                    return Reply::err(Self::ERR_SECRET_RULE);
                }
                if store.set(name, value).is_err() {
                    return Reply::err(Self::ERR_INTERNAL);
                }
                self.audit(s, "integrations setsecret", 1, "");
                Reply::ok(serde_json::json!({ "names": store.names() }).to_string())
            }
            "clearsecret" if !tail.is_empty() => {
                if !crate::integration_secrets::IntegrationSecrets::valid_name(tail) {
                    return Reply::err(Self::ERR_SECRET_RULE);
                }
                if let Err(e) = store.clear(tail) {
                    Log::warn_err("integrations clearsecret failed", &format!("{:?}", e.kind()));
                    self.audit(s, "integrations clearsecret", 0, "");
                    return Reply::err(Self::ERR_INTERNAL);
                }
                self.audit(s, "integrations clearsecret", 1, "");
                Reply::ok(serde_json::json!({ "names": store.names() }).to_string())
            }
            "localapi" if tail.is_empty() && s.kind == PipeKind::Ui => {
                Reply::ok(self.local_api_state().to_string())
            }
            "localapi-token" if tail.is_empty() && s.kind == PipeKind::Ui => {
                // PRIVACY: the new token is returned once to the UI and never stored in plain text.
                match self.local_api.regenerate() {
                    Ok(mut token) => {
                        self.audit(s, "integrations localapi token", 1, "");
                        let mut v = self.local_api_state();
                        v["token"] = Value::String(token.clone());
                        token.zeroize();
                        Reply::ok_wiped(v.to_string())
                    }
                    Err(e) => {
                        Log::warn_err("local api token could not be stored", &e);
                        self.audit(s, "integrations localapi token", 0, "");
                        Reply::err(Self::ERR_INTERNAL)
                    }
                }
            }
            _ => Reply::err(Self::USAGE_INTEGRATIONS),
        }
    }

    fn local_api_state(&self) -> Value {
        let port = self.local_api.listening_port();
        serde_json::json!({
            "tokenSet": self.local_api.token_set(),
            "listening": port != 0,
            "port": port,
        })
    }

    pub fn local_api(&self) -> &Arc<LocalApiShared> {
        &self.local_api
    }

    pub(crate) fn http_session(&self, pid: i32, image: &str) -> ClientSession {
        let mut s = ClientSession::new(PipeKind::Public, pid, image);
        s.http = true;
        if pid > 0 {
            s.created = self.d.agent.process_created(pid);
        }
        s
    }

    pub(crate) fn audit_http(&self, s: &ClientSession, verb: &str) {
        self.audit(s, verb, 0, "");
    }

    pub(crate) fn audit_http_throttled(&self, s: &ClientSession, verb: &str) {
        let key = format!("{}|{}|{}", s.pipe_label(), verb, s.image);
        let merged = self.connect_audit.admit(&key, self.monotonic_now());
        if merged > 0 {
            self.audit(s, verb, merged, "");
        }
    }

    pub(crate) fn audit_http_connect(&self, s: &ClientSession) {
        let key = format!("{}|{}", s.pipe_label(), s.image);
        let merged = self.connect_audit.admit(&key, self.monotonic_now());
        if merged > 0 {
            self.audit(s, "connect", merged, "");
        }
    }
}

fn gate_set_payload(raw: &str) -> Option<(String, Option<String>)> {
    match serde_json::from_str::<Value>(raw).ok()? {
        Value::String(toml) => Some((toml, None)),
        Value::Object(mut o) => match (o.remove("toml"), o.remove("base")) {
            (Some(Value::String(toml)), None) => Some((toml, None)),
            (Some(Value::String(toml)), Some(Value::String(base))) => Some((toml, Some(base))),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn valid_gate_message_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=64).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-' | b':'))
}

fn valid_gate_token(token: &str, max_len: usize) -> bool {
    let b = token.as_bytes();
    (1..=max_len).contains(&b.len())
        && !token.contains("..")
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

pub const OUTSIDE_PAYLOAD_MAX: usize = 60 * 1024;
pub const OUTSIDE_PAYLOAD_DEPTH: usize = 16;

fn json_depth(v: &Value) -> usize {
    match v {
        Value::Array(a) => 1 + a.iter().map(json_depth).max().unwrap_or(0),
        Value::Object(o) => 1 + o.values().map(json_depth).max().unwrap_or(0),
        _ => 0,
    }
}

pub fn validate_outside_payload(raw: &str) -> Result<Option<Value>, &'static str> {
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.len() > OUTSIDE_PAYLOAD_MAX {
        return Err("Payload is larger than 60 KB.");
    }
    let v: Value = serde_json::from_str(raw).map_err(|_| "Payload is not valid JSON.")?;
    if json_depth(&v) > OUTSIDE_PAYLOAD_DEPTH {
        return Err("Payload is nested deeper than 16 levels.");
    }
    Ok(Some(v))
}

pub fn public_result_class(v: Option<&Value>) -> Value {
    let Some(r) = v.and_then(Value::as_str) else {
        return Value::Null;
    };
    let class = match r {
        "ok" => "ok",
        "dry" => "dry",
        _ if r.starts_with("cancelled") => "cancelled",
        _ if r.starts_with("skipped") => "skipped",
        _ if r.starts_with("held") => "held",
        _ => "error",
    };
    Value::String(class.to_string())
}

pub fn public_rule_list(json: &str, status_only: bool) -> String {
    let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
    let rules: Vec<Value> = v
        .get("rules")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|r| {
                    let mut o = serde_json::Map::new();
                    for k in ["name", "enabled", "whileLocked", "lastRun"] {
                        o.insert(k.to_string(), r.get(k).cloned().unwrap_or(Value::Null));
                    }
                    o.insert("lastResult".to_string(), public_result_class(r.get("lastResult")));
                    Value::Object(o)
                })
                .collect()
        })
        .unwrap_or_default();
    if status_only {
        let running = v
            .get("rules")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|r| r.get("running").and_then(Value::as_u64)).sum::<u64>())
            .unwrap_or(0);
        serde_json::json!({ "running": running, "rules": rules }).to_string()
    } else {
        serde_json::json!({ "rules": rules }).to_string()
    }
}

pub fn public_history(json: &str) -> String {
    let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
    let runs: Vec<Value> = v
        .as_array()
        .map(|a| {
            a.iter()
                .map(|r| {
                    serde_json::json!({
                        "start": r.get("start").cloned().unwrap_or(Value::Null),
                        "end": r.get("end").cloned().unwrap_or(Value::Null),
                        "result": public_result_class(r.get("result")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    serde_json::json!({ "runs": runs }).to_string()
}

fn map_gate_reply(res: Result<String, AgentError>) -> Reply {
    match res {
        Ok(json) => Reply::ok(json),
        Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
        Err(AgentError::NotSupported) => Reply::err("Not supported."),
        Err(e) => {
            Log::error_err("gate failed", &e.to_string());
            Reply::err(CommandProcessor::ERR_INTERNAL)
        }
    }
}

fn cancel_lock_cts(lock_cts: &Mutex<CancelSource>) {
    let old = {
        let mut g = lock_cts.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    };
    old.cancel();
}

fn gate_sub_allowed(st: &Settings, caller_key: Option<&str>, was_pinned: bool) -> bool {
    if !st.gate.enabled || !st.gate.allow_outside_trigger {
        return false;
    }
    if let Some(key) = caller_key {
        if st.gate.outside_blocked.iter().any(|b| b == key) || st.ipc.read_blocked.iter().any(|b| b.key == key) {
            return false;
        }
        if was_pinned && !st.gate.outside_clients.iter().any(|c| c == key) {
            return false;
        }
    }
    true
}

fn unlocked_for(kind: PipeKind, s: &Settings, agent: &dyn AgentControl) -> bool {
    if kind == PipeKind::Ui {
        agent.is_unlocked()
    } else {
        // LOCK: public/MCP pipes stay allowed while auto-locked when workWhileLocked is on, never after user Lock.
        !agent.is_user_locked() && (s.ipc.work_while_locked || agent.is_unlocked_for_pipes())
    }
}

fn lock_error_parts(
    kind: PipeKind,
    s: &Settings,
    agent: &dyn AgentControl,
    store_fn: &StoreFn,
    keys: &KeyVault,
) -> Option<&'static str> {
    lock_error_parts_relock(kind, s, agent, store_fn, keys, false)
}

fn lock_error_parts_relock(
    kind: PipeKind,
    s: &Settings,
    agent: &dyn AgentControl,
    store_fn: &StoreFn,
    keys: &KeyVault,
    relock_ok: bool,
) -> Option<&'static str> {
    if !(relock_ok && !agent.is_user_locked()) && !unlocked_for(kind, s, agent) {
        return Some(CommandProcessor::ERR_LOCKED);
    }
    if store_fn().is_none() {
        return Some(if keys.needs_passphrase() {
            CommandProcessor::ERR_LOCKED
        } else {
            CommandProcessor::ERR_NOT_OPEN
        });
    }
    None
}

fn status_for_parts(
    kind: PipeKind,
    mut st: AgentStatus,
    s: &Settings,
    agent: &dyn AgentControl,
    store_fn: &StoreFn,
    keys: &KeyVault,
    password: Option<&UnlockPassword>,
) -> AgentStatus {
    let key_locked = keys.needs_passphrase();
    if key_locked && !st.locked {
        st.locked = true;
        st.unlocked_until = None;
    }
    if kind == PipeKind::Ui {
        st.unlock_needs =
            Some(unlock_needs_parts(key_locked, s, agent, keys, password).to_string());
        return st;
    }
    st.unlock_needs = None;
    st.reindex = None;
    // PRIVACY: other programs do not learn that prompts are skipped now.
    st.bypass = None;
    st.bypass_programs = None;
    if let Some(w) = st.warnings.take() {
        st.warnings = Some(w.into_iter().filter(|c| c != BYPASS_REPLACED).collect::<Vec<_>>()).filter(|w| !w.is_empty());
    }
    st.locked = key_locked || !unlocked_for(kind, s, agent);
    if st.locked {
        st.unlocked_until = None;
    }
    if lock_error_parts(kind, s, agent, store_fn, keys) == Some(CommandProcessor::ERR_LOCKED) {
        st.store = StoreStats::default();
        st.queue = QueueState { pending: 0 };
    }
    st
}

fn passphrase_in_effect(file_mode: &str, setting: &str, hello_missing: bool) -> bool {
    file_mode == KeyVault::MODE_PASSPHRASE
        || (setting == KeyVault::MODE_PASSPHRASE && !hello_missing)
}

fn new_passphrase_pending(
    file_mode: &str,
    setting: &str,
    hello_missing: bool,
    pw_set: bool,
) -> bool {
    file_mode != KeyVault::MODE_PASSPHRASE
        && setting == KeyVault::MODE_PASSPHRASE
        && (!hello_missing || !pw_set)
}

fn unlock_needs_parts(
    key_locked: bool,
    s: &Settings,
    agent: &dyn AgentControl,
    keys: &KeyVault,
    password: Option<&UnlockPassword>,
) -> &'static str {
    if key_locked {
        return if keys.would_set_passphrase() { "newpassphrase" } else { "passphrase" };
    }
    if agent.is_unlocked() {
        return "none";
    }
    let pw_set = password.is_some_and(UnlockPassword::is_set);
    let uses_pw = s.security.unlock_method == "password";
    let hello_missing = !keys.hello_available() && keys.hello_checked();
    if uses_pw {
        return if pw_set { "password" } else { "hello" };
    }
    if br_contracts::developer::effective_require_unlock(s)
        && hello_missing
        && pw_set
        && keys.protection() != KeyVault::MODE_PASSPHRASE
    {
        return "password";
    }
    if keys.key_loaded() {
        if keys.protection() == KeyVault::MODE_PASSPHRASE {
            return "passphrase";
        }
        if new_passphrase_pending(
            keys.protection(),
            &s.security.key_protection,
            hello_missing,
            pw_set,
        ) {
            return "newpassphrase";
        }
    }
    if br_contracts::developer::effective_require_unlock(s) && hello_missing && pw_set {
        return "password";
    }
    "hello"
}

fn audit_queries_for(store: &EncryptedStore, scope: &PurgeScope) -> Vec<String> {
    let needles = EncryptedStore::history_needles(scope);
    let mut queries = HashSet::new();
    for n in &needles {
        queries.insert(n.clone());
        queries.insert(n.to_lowercase());
    }
    if !needles.is_empty()
        && let Ok(hist) = store.history(1000)
    {
        for h in hist {
            let hl = h.q.to_lowercase();
            if needles.iter().any(|n| hl.contains(&n.to_lowercase())) {
                queries.insert(h.q);
            }
        }
    }
    queries.into_iter().collect()
}

fn hello_result_error(res: HelloVerifyResult) -> &'static str {
    match res {
        HelloVerifyResult::DeviceNotPresent | HelloVerifyResult::NotConfiguredForUser => {
            CommandProcessor::ERR_HELLO_NOT_CONFIGURED
        }
        HelloVerifyResult::DisabledByPolicy => CommandProcessor::ERR_HELLO_DISABLED_BY_POLICY,
        HelloVerifyResult::DeviceBusy => CommandProcessor::ERR_HELLO_DEVICE_BUSY,
        HelloVerifyResult::RetriesExhausted => CommandProcessor::ERR_HELLO_RETRIES_EXHAUSTED,
        HelloVerifyResult::TimedOut => CommandProcessor::ERR_HELLO_TIMED_OUT,
        HelloVerifyResult::Canceled | HelloVerifyResult::Error | HelloVerifyResult::Verified => {
            CommandProcessor::ERR_UNLOCK_CANCELLED
        }
    }
}

fn is_replay_purge_refusal(e: &AgentError) -> bool {
    matches!(e, AgentError::InvalidOperation(m) if CommandProcessor::REPLAY_PURGE_REFUSALS.contains(&m.as_str()))
}

fn only_unlock_method(root: &Value) -> bool {
    let Some(obj) = root.as_object() else {
        return false;
    };
    if obj.len() != 1 {
        return false;
    }
    let Some(sec) = obj.get("security").and_then(Value::as_object) else {
        return false;
    };
    sec.len() == 1 && sec.get("unlockMethod").is_some_and(Value::is_string)
}

pub(crate) mod mcp;
mod reads;
mod backup;
pub use mcp::gate_diff;

fn split_verb(line: &str) -> (&str, &str) {
    let t = line.trim();
    match t.find(' ') {
        Some(sp) => (&t[..sp], t[sp + 1..].trim_start_matches(' ')),
        None => (t, ""),
    }
}

fn raw_rest(line: &str) -> &str {
    let t = line.trim_start();
    match t.find(' ') {
        Some(sp) => &t[sp + 1..],
        None => "",
    }
}

fn json_str<'a>(root: &'a Value, name: &str) -> Option<&'a str> {
    root.as_object()?.get(name)?.as_str()
}

fn cancel_on_close(stream: &PipeStream, cts: &Arc<CancelSource>) -> std::io::Result<thread::JoinHandle<()>> {
    let stream = stream.clone();
    let cts = cts.clone();
    let ct = cts.token();
    thread::Builder::new()
        .name("BetterRecall.SubDrain".to_string())
        .spawn(move || {
            let mut buf = [0u8; 256];
            while let Ok(n) = stream.read(&mut buf, None, &ct) {
                if n == 0 {
                    break;
                }
            }
            cts.cancel();
        })
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

#[cfg(test)]
mod describe_ticket_tests {
    use super::*;

    fn ticket(drop_at: Instant) -> DescribeTicket {
        DescribeTicket {
            capture_id: "c".to_string(),
            image: OutgoingImage {
                bytes: vec![1, 2, 3],
                mime: "image/png".to_string(),
                width: 1,
                height: 1,
                redacted: false,
            },
            expires: Instant::now(),
            drop_at,
            provider: String::new(),
            endpoint: String::new(),
            model: String::new(),
        }
    }

    #[test]
    fn sweep_drops_expired_and_returns_next_deadline() {
        let _why = br_testwhy::why!("A4 (8d46ade): Describe preview tickets survived expiry; sweeper must drop expired tickets and schedule the next deadline (agents.md 5)");
        let now = Instant::now();
        let later = now + Duration::from_secs(60);
        let latest = now + Duration::from_secs(90);
        let mut all: HashMap<u64, HashMap<String, DescribeTicket>> = HashMap::new();
        all.entry(1).or_default().insert("old".into(), ticket(now));
        all.entry(1)
            .or_default()
            .insert("new".into(), ticket(latest));
        all.entry(2)
            .or_default()
            .insert("only-old".into(), ticket(now));
        all.entry(3)
            .or_default()
            .insert("mid".into(), ticket(later));

        assert_eq!(Some(later), sweep_expired_tickets(&mut all, now));
        assert_eq!(2, all.len(), "a session left with no ticket is removed");
        assert!(all[&1].contains_key("new") && !all[&1].contains_key("old"));
        assert!(all[&3].contains_key("mid"));

        assert_eq!(None, sweep_expired_tickets(&mut all, latest));
        assert!(all.is_empty());
    }

    #[test]
    fn clear_bumps_epoch_and_drops_all() {
        let _why = br_testwhy::why!("A4 (8d46ade): Describe preview could finish after lock/panic during redaction; clear must bump describe epoch and drop all tickets (agents.md 5)");
        let tickets: DescribeTickets = Arc::new(Mutex::new(HashMap::new()));
        tickets
            .lock()
            .unwrap()
            .entry(7)
            .or_default()
            .insert("t".into(), ticket(Instant::now()));
        let epoch = AtomicU64::new(5);
        clear_describe_tickets(&tickets, &epoch);
        assert_eq!(6, epoch.load(Ordering::Acquire));
        assert!(tickets.lock().unwrap().is_empty());
    }

    #[test]
    fn gate_set_takes_the_rules_with_and_without_their_start_s20_e6() {
        let _why = br_testwhy::why!("s20 E6: an editor save silently undid rule changes made elsewhere; gate set carries the hash of the rules the edit started from, and clients that send only the text keep working");
        assert_eq!(Some(("a = 1".into(), None)), gate_set_payload("\"a = 1\""));
        assert_eq!(
            Some(("a = 1".into(), Some("ab".into()))),
            gate_set_payload(r#"{"toml":"a = 1","base":"ab"}"#)
        );
        assert_eq!(None, gate_set_payload(r#"{"toml":"a = 1","base":5}"#), "a broken base never saves over newer rules");
        assert_eq!(None, gate_set_payload("a = 1"));
    }

    #[test]
    fn rule_assist_send_stops_when_the_client_leaves_s20_e15() {
        let _why = br_testwhy::why!("s20 E15: Cancel in AI Rule Assist left the request running and billed; the verb is long running, so the agent aborts it when the UI closes the connection");
        assert!(CommandProcessor::is_long_running(PipeKind::Ui, r#"ai ruleassist-send {"name":"a"}"#));
        assert!(!CommandProcessor::is_long_running(PipeKind::Ui, r#"ai ruleassist-preview {"name":"a"}"#));
        assert!(!CommandProcessor::is_long_running(PipeKind::Public, r#"ai ruleassist-send {"name":"a"}"#));
    }

    #[test]
    fn sweeper_drops_expired_ticket_then_stops() {
        let _why = br_testwhy::why!("A4 (8d46ade): Describe ticket sweeper must drop expired screenshot tickets and stop its background thread when empty (agents.md 5)");
        let tickets: DescribeTickets = Arc::new(Mutex::new(HashMap::new()));
        tickets.lock().unwrap().entry(1).or_default().insert(
            "t".into(),
            ticket(Instant::now() + Duration::from_millis(50)),
        );
        let running = Arc::new(AtomicBool::new(false));
        ensure_describe_sweeper(&tickets, &running);
        ensure_describe_sweeper(&tickets, &running);
        let deadline = Instant::now() + Duration::from_secs(5);
        while (running.load(Ordering::Acquire) || !tickets.lock().unwrap().is_empty())
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(tickets.lock().unwrap().is_empty());
        assert!(!running.load(Ordering::Acquire));
    }
}
