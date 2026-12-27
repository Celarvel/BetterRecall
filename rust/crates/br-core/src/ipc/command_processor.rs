// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Command processor for the UI, public IPC, and MCP pipes (`CommandProcessor.cs` + `CommandProcessor.Chat.cs`).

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
    pub const USAGE_NOTICE: &'static str = "Usage: notice dismiss <code>";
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

    pub fn parse_search(
        rest: &str,
        default_limit: i32,
        max_limit: i32,
    ) -> Result<SearchRequest, &'static str> {
        let text = rest.trim();
        if text.is_empty() {
            return Err(Self::USAGE_SEARCH);
        }
        if !text.starts_with('{') {
            if text.encode_utf16().count() > 1024 {
                return Err("Invalid q.");
            }
            return Ok(SearchRequest {
                q: text.to_string(),
                limit: Some(default_limit),
                offset: None,
                from: None,
                to: None,
                app: None,
                kind: None,
                mode: SearchMode::Hybrid,
                site: None,
            });
        }
        let root: Value = serde_json::from_str(text).map_err(|_| Self::ERR_JSON)?;
        let Some(obj) = root.as_object() else {
            return Err(Self::ERR_JSON);
        };
        let mut q: Option<String> = None;
        let mut limit = default_limit;
        let mut offset: Option<i32> = None;
        let mut from: Option<DateTime<Utc>> = None;
        let mut to: Option<DateTime<Utc>> = None;
        let mut app: Option<String> = None;
        let mut kinds: Option<Vec<CaptureKind>> = None;
        let mut mode = SearchMode::Hybrid;
        let mut site: Option<String> = None;

        for (k, v) in obj {
            match k.as_str() {
                "q" => {
                    let Some(s) = v.as_str() else {
                        return Err("Invalid q.");
                    };
                    q = Some(s.trim().to_string());
                }
                "limit" => {
                    let Some(l) = v.as_i64() else {
                        return Err("Invalid limit.");
                    };
                    if l < 1 {
                        return Err("Invalid limit.");
                    }
                    limit = l.min(max_limit as i64) as i32;
                }
                "offset" => {
                    let Some(o) = v.as_i64() else {
                        return Err("Invalid offset.");
                    };
                    if !(0..=10_000).contains(&o) {
                        return Err("Invalid offset.");
                    }
                    offset = Some(o as i32);
                }
                "from" => {
                    let Some(s) = v.as_str() else {
                        return Err("Invalid from.");
                    };
                    let Some(dt) = Self::try_iso(s) else {
                        return Err("Invalid from.");
                    };
                    from = Some(dt);
                }
                "to" => {
                    let Some(s) = v.as_str() else {
                        return Err("Invalid to.");
                    };
                    let Some(dt) = Self::try_iso(s) else {
                        return Err("Invalid to.");
                    };
                    to = Some(dt);
                }
                "app" => {
                    if v.is_null() {
                        continue;
                    }
                    let Some(s) = v.as_str() else {
                        return Err("Invalid app.");
                    };
                    if s.trim().is_empty() || s.encode_utf16().count() > 260 {
                        return Err("Invalid app.");
                    }
                    app = Some(s.trim().to_string());
                }
                "site" => {
                    if v.is_null() {
                        continue;
                    }
                    let Some(s) = v.as_str() else {
                        return Err("Invalid site.");
                    };
                    let norm = EncryptedStore::normalize_site(Some(s));
                    if norm.is_empty() {
                        return Err("Invalid site.");
                    }
                    site = Some(norm);
                }
                "kind" => {
                    let Some(arr) = v.as_array() else {
                        return Err("Invalid kind.");
                    };
                    let mut ks = Vec::new();
                    for item in arr {
                        let Some(sv) = item.as_str() else {
                            return Err("Invalid kind.");
                        };
                        let ck = match sv.to_ascii_lowercase().as_str() {
                            "screen" => CaptureKind::Screen,
                            "audio" => CaptureKind::Audio,
                            "replay" => CaptureKind::Replay,
                            _ => return Err("Invalid kind."),
                        };
                        if !ks.contains(&ck) {
                            ks.push(ck);
                        }
                    }
                    if ks.is_empty() {
                        return Err("Invalid kind.");
                    }
                    kinds = Some(ks);
                }
                "mode" => {
                    let Some(sv) = v.as_str() else {
                        return Err("Invalid mode.");
                    };
                    mode = match sv.to_ascii_lowercase().as_str() {
                        "hybrid" => SearchMode::Hybrid,
                        "text" => SearchMode::Text,
                        "vector" => SearchMode::Vector,
                        _ => return Err("Invalid mode."),
                    };
                }
                _ => {}
            }
        }
        let Some(q_val) = q else {
            return Err("Invalid q.");
        };
        let q_len = q_val.encode_utf16().count();
        if q_len == 0 || q_len > 1024 {
            return Err("Invalid q.");
        }
        if let (Some(f), Some(t)) = (from, to)
            && f >= t
        {
            return Err("Invalid from.");
        }
        Ok(SearchRequest {
            q: q_val,
            limit: Some(limit),
            offset,
            from,
            to,
            app,
            kind: kinds,
            mode,
            site,
        })
    }

    pub fn try_iso(s: &str) -> Option<DateTime<Utc>> {
        let trimmed = s.trim();
        if trimmed.is_empty() || !trimmed.as_bytes()[0].is_ascii_digit() {
            return None;
        }
        utc_timestamp::parse_utc(trimmed).ok()
    }

    pub fn export_io_error(e: &std::io::Error) -> &'static str {
        if Self::disk_full(e) { Self::ERR_DRIVE_FULL } else { "Export failed." }
    }

    fn disk_full(e: &std::io::Error) -> bool {
        const HANDLE_DISK_FULL: i32 = 39;
        const DISK_FULL: i32 = 112;
        matches!(e.raw_os_error(), Some(HANDLE_DISK_FULL | DISK_FULL))
    }

    fn rate_limited(&self, s: &ClientSession) -> bool {
        if s.kind == PipeKind::Ui {
            return false;
        }
        let now = self.monotonic_now();
        let queue = if s.kind == PipeKind::Mcp {
            &self.mcp_searches
        } else {
            &self.public_searches
        };
        let mut times = queue.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(&front) = times.front() {
            if now.saturating_duration_since(front) >= Duration::from_secs(60) {
                times.pop_front();
            } else {
                break;
            }
        }
        if times.len() >= self.settings().ipc.max_search_per_minute.max(0) as usize {
            return true;
        }
        times.push_back(now);
        false
    }

    // PRIVACY: the typed words go to the worker and nowhere else: no log line, no audit row, no store, and errors don't repeat them.
    fn embed_words_verb(&self, s: &ClientSession, text: &str, ct: &CancelToken) -> Reply {
        if s.kind != PipeKind::Ui {
            return Reply::err("Unknown command 'embed-words'.");
        }
        if text.chars().count() > Self::EMBED_WORDS_MAX_CHARS {
            return Reply::err("The text is too long.");
        }
        {
            let now = self.monotonic_now();
            let mut times = self.embedded_words.lock().unwrap_or_else(|e| e.into_inner());
            while times.front().is_some_and(|t| now.saturating_duration_since(*t) >= Duration::from_secs(1)) {
                times.pop_front();
            }
            if times.len() >= Self::EMBED_WORDS_PER_SECOND {
                return Reply::err(Self::ERR_RATE);
            }
            times.push_back(now);
        }
        let to = CancelSource::with_timeout(ct, Self::EMBED_WORDS_WAIT);
        let found = self.d.embedder.embed_words(text.trim(), &to.token());
        let ready = found.is_some();
        let v = found.unwrap_or_default();
        let top = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let vector = if top > 0.0 { v.iter().map(|x| (x / top * 127.0).round() as i8).collect() } else { Vec::new() };
        Reply::ok(CoreJson::to_string(&br_contracts::EmbedWordsReply { ready, vector }).unwrap())
    }

    fn search(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let sw = Instant::now();
        let ipc = self.settings().ipc;
        let max = if s.kind == PipeKind::Ui {
            ipc.max_results.max(Self::UI_MAX_RESULTS)
        } else {
            ipc.max_results
        };
        let req = match Self::parse_search(rest, ipc.default_results.min(max), max) {
            Ok(r) => r,
            Err(e) => return Reply::err(e),
        };
        if let Some(locked) = self.lock_error_for(s) {
            if s.http {
                self.audit(s, "search refused locked", 0, "");
            }
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "search", ct) {
            return no;
        }
        if self.rate_limited(s) {
            if s.http {
                self.audit(s, "search refused rate", 0, "");
            }
            return Reply::err(Self::ERR_RATE);
        }
        let Some(mut store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };

        let mut qv: Vec<f32> = Vec::new();
        let mut degraded: Option<String> = None;
        if req.mode != SearchMode::Text {
            let worker_cold = !self.d.embedder.warm();
            let cold = worker_cold && req.mode != SearchMode::Vector;
            let wait_dur = if cold {
                Duration::from_millis(self.cold_embed_wait_ms.load(Ordering::Acquire).max(1) as u64)
            } else if req.mode == SearchMode::Vector {
                Self::VECTOR_EMBED_WAIT
            } else {
                Self::WARM_EMBED_WAIT
            };
            let to = CancelSource::with_timeout(ct, wait_dur);
            match self.d.embedder.embed_query(&req.q, &to.token()) {
                Ok(v) => qv = v,
                Err(EmbedError::Cancelled) if ct.is_cancelled() => {
                    return Reply::err_close(Self::ERR_INTERNAL);
                }
                Err(err) => {
                    let is_timeout = matches!(err, EmbedError::Cancelled);
                    Log::warn(if req.mode == SearchMode::Vector {
                        "query embedding failed, vector search has no answer"
                    } else {
                        "query embedding failed, text-only search"
                    });
                    qv.clear();
                    degraded = Some(
                        if is_timeout {
                            "vector".to_string()
                        } else {
                            "vector-unavailable".to_string()
                        },
                    );
                }
            }
            if let Some(locked) = self.lock_error_for(s) {
                if s.http {
                    self.audit(s, "search refused locked", 0, "");
                }
                return Reply::err(locked);
            }
            let Some(st2) = (self.d.store)() else {
                return Reply::err(self.not_open_error());
            };
            store = st2;
        }

        let mut resp = if req.mode == SearchMode::Vector && qv.is_empty() {
            SearchResponse {
                count: 0,
                truncated: false,
                took_ms: 0,
                results: Vec::new(),
                degraded: None,
                has_more: false,
            }
        } else {
            match store.search(&req, &qv, max, self.max_response_bytes(s.kind)) {
                Ok(r) => r,
                Err(e) => {
                    Log::error_err("search failed", &e.to_string());
                    return Reply::err(Self::ERR_INTERNAL);
                }
            }
        };
        if degraded.is_some() {
            resp.degraded = degraded;
        }
        let weak_below = self.settings().index.weak_match_below;
        if weak_below > 0.0 {
            for h in &mut resp.results {
                h.weak = !h.text_match && f64::from(h.cosine.unwrap_or(0.0)) < weak_below;
            }
        }
        if s.kind == PipeKind::Mcp {
            mcp::mask_hits(&store, &mut resp, self.max_response_bytes(s.kind));
        }
        resp.took_ms = sw.elapsed().as_millis() as i64;
        if let Some(locked) = self.lock_error_for(s) {
            if s.http {
                self.audit(s, "search refused locked", 0, "");
            }
            return Reply::err(locked);
        }
        self.audit(s, "search", resp.count, &self.query_hash(&req.q));
        Reply::ok(CoreJson::to_string(&resp).unwrap())
    }

    fn latest(&self, s: &ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        let n = match args {
            [] => 1i32,
            [raw] if raw.bytes().all(|b| b.is_ascii_digit()) => match raw.parse::<i32>() {
                Ok(v) if (1..=20).contains(&v) => v,
                _ => return Reply::err(Self::USAGE_LATEST),
            },
            _ => return Reply::err(Self::USAGE_LATEST),
        };
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "latest", ct) {
            return no;
        }
        if self.rate_limited(s) {
            return Reply::err(Self::ERR_RATE);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let mut resp = match store.latest(n, self.max_response_bytes(s.kind)) {
            Ok(r) => r,
            Err(e) => {
                Log::error_err("latest failed", &e.to_string());
                return Reply::err(Self::ERR_INTERNAL);
            }
        };
        if s.kind == PipeKind::Mcp {
            resp.results.reverse();
            mcp::mask_hits(&store, &mut resp, self.max_response_bytes(s.kind));
            resp.results.reverse();
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        self.audit(s, "latest", resp.count, "");
        Reply::ok(CoreJson::to_string(&resp).unwrap())
    }

    fn get_capture(&self, s: &ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        if args.len() != 1 {
            return Reply::err(Self::USAGE_GET);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "get", ct) {
            return no;
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let mut d = match store.get(args[0]) {
            Ok(v) => v,
            Err(_) => return Reply::err(Self::ERR_INTERNAL),
        };
        if s.kind == PipeKind::Mcp
            && let Some(d) = d.as_mut()
        {
            mcp::mask_detail(d);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        self.audit(s, "get", i32::from(d.is_some()), "");
        let Some(detail) = d else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        let budget = self.max_response_bytes(s.kind).saturating_sub(32);
        Reply::ok(Self::fit_detail(&detail, budget))
    }

    pub fn fit_detail(d: &CaptureDetail, budget: usize) -> String {
        let mut json = CoreJson::to_string(d).unwrap();
        if json.len() <= budget {
            return json;
        }
        let mut cur = d.clone();
        for _ in 0..24 {
            if cur.text.is_empty() || json.len() <= budget {
                break;
            }
            let over = json.len() - budget;
            let char_count = cur.text.chars().count();
            let cut = (over / 2 + 1).clamp(1, char_count);
            cur.text = cur.text.chars().take(char_count - cut).collect();
            json = CoreJson::to_string(&cur).unwrap();
        }
        json
    }

    fn thumb(&self, s: &ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        if s.kind == PipeKind::Public && !self.settings().ipc.allow_thumbnails {
            return Reply::err(Self::ERR_THUMBS_OFF);
        }
        if args.is_empty() || args.len() > 2 {
            return Reply::err(Self::USAGE_THUMB);
        }
        let mut width = 320i32;
        if args.len() == 2 {
            if !args[1].bytes().all(|b| b.is_ascii_digit()) {
                return Reply::err(Self::USAGE_THUMB);
            }
            let Ok(w) = args[1].parse::<i32>() else {
                return Reply::err(Self::USAGE_THUMB);
            };
            if !(64..=1280).contains(&w) {
                return Reply::err("Invalid width.");
            }
            width = w;
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "thumb", ct) {
            return no;
        }
        let t = self.d.thumbnailer.get_thumb(args[0], width, ct);
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if s.kind != PipeKind::Ui {
            self.audit(s, "thumb", i32::from(t.is_some()), "");
        }
        let Some(thumb) = t else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        Reply::ok(CoreJson::to_string(&thumb).unwrap())
    }

    fn capture_info(&self, s: &ClientSession, args: &[&str]) -> Reply {
        if args.len() != 1 {
            return Reply::err(Self::USAGE_INFO);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let info = match store.get_info(args[0]) {
            Ok(v) => v,
            Err(_) => return Reply::err(Self::ERR_INTERNAL),
        };
        self.audit(s, "info", i32::from(info.is_some()), "");
        let Some(info) = info else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        Reply::ok(CoreJson::to_string(&info).unwrap())
    }

    fn keyframe(&self, s: &ClientSession, args: &[&str]) -> Reply {
        if args.len() != 1 {
            return Reply::err(Self::USAGE_KEYFRAME);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let t = match store.get_keyframe(args[0]) {
            Ok(v) => v,
            Err(_) => return Reply::err(Self::ERR_INTERNAL),
        };
        self.audit(s, "keyframe", i32::from(t.is_some()), "");
        let Some(kf) = t else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        let mut ui = self.d.thumbnailer.transcode(kf, "ui");
        let reply = Reply::ok(CoreJson::to_string(&ui).unwrap());
        ui.bytes.zeroize();
        reply
    }

    fn logs_export(&self, rest: &str) -> Reply {
        #[derive(serde::Deserialize)]
        struct Req {
            path: String,
            #[serde(default)]
            ui: String,
        }
        if rest.is_empty() {
            return Reply::err(Self::USAGE_LOGS_EXPORT);
        }
        let Ok(r) = serde_json::from_str::<Req>(rest) else {
            return Reply::err(Self::ERR_JSON);
        };
        if !crate::log_export::valid_dest(&r.path) {
            return Reply::err("Invalid path.");
        }
        let Some(home) = self.d.home.as_ref() else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        let logs = br_contracts::DataPaths::logs_dir(home);
        let ui: String = r.ui.chars().take(64 * 1024).collect();
        match crate::log_export::write_bundle(
            &logs,
            std::path::Path::new(r.path.trim()),
            &self.d.agent.diag_report(),
            &ui,
            Self::APP_VERSION,
        ) {
            Ok(res) => Reply::ok(CoreJson::to_string(&res).unwrap()),
            Err(e) => {
                Log::warn(&format!("logs export failed: {e}"));
                Reply::err(&format!("Could not write the file: {e}"))
            }
        }
    }

    fn export(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        if rest.is_empty() {
            return Reply::err(Self::USAGE_EXPORT);
        }
        let r: ExportRequest = match serde_json::from_str(rest) {
            Ok(v) => v,
            Err(_) => return Reply::err(Self::ERR_JSON),
        };
        if r.from >= r.to {
            return Reply::err("Invalid from.");
        }
        if !r.dry_run
            && (r.path.trim().is_empty()
                || !is_abs_path(&r.path)
                || !r.path.to_ascii_lowercase().ends_with(".zip")
                || r.path
                    .chars()
                    .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*')))
        {
            return Reply::err("Invalid path.");
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        if r.dry_run {
            return match CaptureExporter::count(&store, &r) {
                Ok(res) => Reply::ok(CoreJson::to_string(&res).unwrap()),
                Err(_) => Reply::err(Self::ERR_INTERNAL),
            };
        }

        let lock_tok = self.lock_token(s.kind);
        let linked = CancelSource::linked2(ct, &lock_tok);
        let linked_tok = linked.token();
        let cancel_flag = Arc::new(AtomicBool::new(linked_tok.is_cancelled()));
        let cancel_flag_cb = cancel_flag.clone();
        let _reg = linked_tok.on_cancel(move || cancel_flag_cb.store(true, Ordering::Release));

        let thumbs = self.d.thumbnailer.clone();
        let _export_guard = ActiveExportGuard::acquire(&self.active_exports);

        let is_locked = || self.is_locked(s.kind);
        let res = CaptureExporter::write_with_lock(
            &store,
            &r,
            move |kf, target| thumbs.transcode(kf, target),
            Some(is_locked),
            Some(&cancel_flag),
        );
        match res {
            Ok(result) => {
                if self.is_locked(s.kind) {
                    let _ = fs::remove_file(&r.path);
                    return Reply::err(Self::ERR_LOCKED);
                }
                self.audit(s, "export", result.count, "");
                Reply::ok(CoreJson::to_string(&result).unwrap())
            }
            Err(StoreError::ExportLocked) => Reply::err(Self::ERR_LOCKED),
            Err(StoreError::Cancelled) if !ct.is_cancelled() => Reply::err(Self::ERR_LOCKED),
            Err(StoreError::Cancelled) => Reply::err_close(Self::ERR_INTERNAL),
            Err(StoreError::ExportPurged) => {
                Log::info("export aborted: a purge ran during it");
                Reply::err(Self::ERR_PURGED_DURING)
            }
            Err(StoreError::Io(e)) => {
                Log::warn_err("export failed", &e.to_string());
                Reply::err(Self::export_io_error(&e))
            }
            Err(StoreError::DirectoryNotFound) => {
                Log::warn("export failed: directory not found");
                Reply::err("Export failed.")
            }
            Err(e) => {
                Log::error_err("export failed", &e.to_string());
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    fn timeline_days(&self, s: &ClientSession, starts: &[&str]) -> Reply {
        let parsed: Option<Vec<_>> = starts.iter().map(|a| Self::try_iso(a)).collect();
        let Some(starts) = parsed.filter(|v| (2..=32).contains(&v.len()) && v.is_sorted_by(|a, b| a < b)) else {
            return Reply::err(Self::USAGE_TIMELINE);
        };
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(items) = store.timeline_counts(&starts) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        self.audit(s, "timeline", items.iter().sum::<i64>().min(i64::from(i32::MAX)) as i32, "");
        Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
    }

    fn timeline(&self, s: &ClientSession, args: &[&str]) -> Reply {
        if let Some((&"days", starts)) = args.split_first() {
            return self.timeline_days(s, starts);
        }
        if !(2..=3).contains(&args.len()) {
            return Reply::err(Self::USAGE_TIMELINE);
        }
        let (Some(from), Some(to)) = (Self::try_iso(args[0]), Self::try_iso(args[1])) else {
            return Reply::err(Self::USAGE_TIMELINE);
        };
        let mut limit = 500i32;
        if args.len() == 3 {
            if !args[2].bytes().all(|b| b.is_ascii_digit()) {
                return Reply::err(Self::USAGE_TIMELINE);
            }
            let Ok(l) = args[2].parse::<i32>() else {
                return Reply::err(Self::USAGE_TIMELINE);
            };
            if l < 1 {
                return Reply::err("Invalid limit.");
            }
            limit = l.min(5000);
        }
        if from >= to {
            return Reply::err("Invalid from.");
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(items) = store.timeline(from, to, limit) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        self.audit(s, "timeline", items.len() as i32, "");
        Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
    }

    fn pauses(&self, s: &ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        const USAGE: &str = "Usage: pauses <from> <to>";
        let [a, b] = args else {
            return Reply::err(USAGE);
        };
        let (Some(from), Some(to)) = (Self::try_iso(a), Self::try_iso(b)) else {
            return Reply::err(USAGE);
        };
        if from >= to {
            return Reply::err("Invalid from.");
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        if let Some(no) = self.read_refused(s, "pauses", ct) {
            return no;
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        match store.pause_spans(from, to) {
            Ok(spans) => {
                if s.kind != PipeKind::Ui {
                    self.audit(s, "pauses", spans.len() as i32, "");
                }
                Reply::ok(CoreJson::to_string(&spans).unwrap())
            }
            Err(_) => Reply::err(Self::ERR_INTERNAL),
        }
    }

    fn audit_verb(&self, s: &ClientSession, args: &[&str]) -> Reply {
        let mut limit = 200i32;
        if args.len() > 1 {
            return Reply::err(Self::USAGE_AUDIT);
        }
        if args.len() == 1 {
            if !args[0].bytes().all(|b| b.is_ascii_digit()) {
                return Reply::err(Self::USAGE_AUDIT);
            }
            let Ok(l) = args[0].parse::<i32>() else {
                return Reply::err(Self::USAGE_AUDIT);
            };
            limit = l;
        }
        if !(1..=10_000).contains(&limit) {
            return Reply::err("Invalid limit.");
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(items) = store.read_audit(limit) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
    }

    fn facets(&self, s: &ClientSession, args: &[&str]) -> Reply {
        let (from, to) = if args.len() == 2 {
            let (Some(f), Some(t)) = (Self::try_iso(args[0]), Self::try_iso(args[1])) else {
                return Reply::err(Self::USAGE_FACETS);
            };
            if f >= t {
                return Reply::err("Invalid from.");
            }
            (Some(f), Some(t))
        } else if args.is_empty() {
            (None, None)
        } else {
            return Reply::err(Self::USAGE_FACETS);
        };
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(r): Result<FacetsReply, _> = store.facets(from, to, 30) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        Reply::ok(CoreJson::to_string(&r).unwrap())
    }

    fn history(&self, s: &ClientSession, rest: &str) -> Reply {
        let (sub, text) = split_verb(rest);
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let p = self.settings().privacy;
        let max = p.search_history_max.clamp(10, 1000);
        match sub.to_ascii_lowercase().as_str() {
            "" => {
                let items: Vec<HistoryEntry> = if p.search_history {
                    store.history(max).unwrap_or_default()
                } else {
                    Vec::new()
                };
                Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
            }
            "add" if !text.trim().is_empty() && text.trim().encode_utf16().count() <= 1024 => {
                if p.search_history {
                    let _ = store.add_history(text.trim(), self.now(), max);
                }
                Reply::ok("null".to_string())
            }
            "delete" if !text.trim().is_empty() => {
                let _ = store.delete_history(Some(text.trim()));
                Reply::ok("null".to_string())
            }
            "clear" if text.is_empty() => {
                let _ = store.delete_history(None);
                Reply::ok("null".to_string())
            }
            _ => Reply::err(Self::USAGE_HISTORY),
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

    fn new_purge_token(&self, s: &mut ClientSession, scope: Option<PurgeScope>) -> String {
        let now = self.monotonic_now();
        s.purge_tokens.retain(|_, v| v.expires > now);
        let mut bytes = [0u8; 16];
        win32::fill_random(&mut bytes);
        let token = hex_lower(&bytes);
        let span = scope.as_ref().and_then(|sc| {
            if sc.kind == "last"
                && let (Some(f), Some(t)) = (sc.from, sc.to)
            {
                Some(t.signed_duration_since(f))
            } else {
                None
            }
        });
        s.purge_tokens.insert(
            token.clone(),
            PurgeTicket {
                scope,
                expires: now + Duration::from_secs(30),
                span,
            },
        );
        token
    }

    fn purge(
        &self,
        s: &mut ClientSession,
        args: &[&str],
        raw_rest: &str,
        ct: &CancelToken,
    ) -> Reply {
        let ui = s.kind == PipeKind::Ui;
        if !ui {
            if !self.settings().ipc.allow_control {
                return Reply::err(Self::ERR_CONTROL_OFF);
            }
            if !self.settings().ipc.allow_purge {
                return Reply::err(Self::ERR_PURGE_OFF);
            }
            if let Some(locked) = self.lock_error_for(s) {
                return Reply::err(locked);
            }
        }
        let usage = if ui {
            Self::USAGE_PURGE_UI
        } else {
            Self::USAGE_PURGE
        };
        if args.is_empty() {
            return Reply::err(usage);
        }
        let sub = args[0].to_ascii_lowercase();
        // PRIVACY: the preview of a purge says how many captures an app or a site has, so it needs the approval to read.
        if sub != "confirm"
            && let Some(no) = self.read_refused(s, "purge preview", ct)
        {
            return no;
        }
        if ui
            && sub != "all"
            && sub != "confirm"
            && let Some(locked) = self.lock_error_for(s)
        {
            return Reply::err(locked);
        }

        let scope = match sub.as_str() {
            "confirm" => {
                if args.len() != 2 {
                    return Reply::err(usage);
                }
                let Some(ticket) = s.purge_tokens.remove(args[1]) else {
                    return Reply::err(Self::ERR_TOKEN);
                };
                if ticket.expires <= self.monotonic_now() {
                    return Reply::err(Self::ERR_TOKEN);
                }
                if ui
                    && ticket.scope.is_some()
                    && let Some(locked) = self.lock_error_for(s)
                {
                    return Reply::err(locked);
                }
                let Some(sc) = ticket.scope else {
                    let all = (self.d.purge_all)(ct);
                    if let Some(ref chat) = self.chat {
                        chat.clear();
                    }
                    let undeleted = self
                        .d
                        .purge_all_undeleted
                        .as_ref()
                        .map(|f| f())
                        .filter(|&v| v > 0);
                    return Reply::ok(
                        CoreJson::to_string(&PurgeResult {
                            purged: all,
                            undeleted,
                        })
                        .unwrap(),
                    );
                };
                let Some(st) = (self.d.store)() else {
                    return Reply::err(self.not_open_error());
                };
                let scope2 = match ticket.span {
                    Some(span) => PurgeScope::last(span),
                    None => sc,
                };
                let audit_queries = if scope2.kind == "app" || scope2.kind == "site" {
                    Some(audit_queries_for(&st, &scope2))
                } else {
                    None
                };
                // PRIVACY: hashes and open chats are cleared also when a step of the purge failed; the reply says so afterwards.
                let (mut n, mut undeleted, mut failed) = (None, None, Self::ERR_INTERNAL.to_string());
                match st.purge(&scope2) {
                    Ok(rows) => n = Some(rows),
                    Err(StoreError::ImagesLeft { rows, images, unreadable, reason }) => {
                        Log::warn_err("purge: images left on disk", &reason);
                        n = Some(rows);
                        undeleted = Some((images, unreadable));
                    }
                    Err(e @ StoreError::PurgePending) => failed = e.to_string(),
                    Err(e) => Log::warn_err("purge", &e.to_string()),
                }
                if let Some(queries) = audit_queries
                    && !queries.is_empty()
                {
                    let mut hashes: Vec<String> = Vec::new();
                    let mut seen = HashSet::new();
                    for q in queries {
                        for h in [self.query_hash(&q), Self::sha256_hex(&q)] {
                            if !h.is_empty() && seen.insert(h.clone()) {
                                hashes.push(h);
                            }
                        }
                    }
                    if let Err(e) = st.clear_audit_query_hashes(&hashes) {
                        Log::warn_err("purge: audit hashes", &e.to_string());
                        n = None;
                    }
                }
                if let Some(ref chat) = self.chat {
                    let window = scope2.kind == "last" || scope2.kind == "range";
                    chat.forget_captures(
                        |id| st.get(id).ok().flatten().is_none(),
                        if window { scope2.from } else { None },
                        if window { scope2.to } else { None },
                    );
                }
                if let Some((images, unreadable)) = undeleted {
                    self.d.agent.notify_privacy(
                        "Some images are not deleted yet",
                        &Self::images_left_text(images, unreadable),
                    );
                }
                let Some(n) = n else {
                    return Reply::err(&failed);
                };
                self.audit(s, "purge", n as i32, "");
                self.tell_replays_kept(&scope2, n);
                return Reply::ok(
                    CoreJson::to_string(&PurgeResult {
                        purged: n as i32,
                        undeleted: undeleted.map(|(images, unreadable)| images as i32 + i32::from(unreadable)),
                    })
                    .unwrap(),
                );
            }
            "all" if ui => {
                if self.d.keys.wrong_account() {
                    return Reply::err(Self::ERR_WRONG_ACCOUNT);
                }
                let pw = self.d.password.as_deref();
                let recent_unlock = self.recent(&self.last_unlock);
                let recent_nh = self.recent(&self.last_no_hello_purge);
                let recent_nh_pw = self.recent(&self.last_no_hello_purge_pw);

                let locked_wipe = self.hello_missing() && recent_nh;
                if args.len() == 1 {
                    let pw_authed_nh = self.hello_missing() && recent_nh_pw;
                    if !recent_unlock && !pw_authed_nh {
                        if locked_wipe {
                            return Reply::err(Self::ERR_PURGE_CONFIRM_DELETE);
                        }
                        return Reply::err(Self::ERR_UNLOCK_REQUIRED);
                    }
                } else if args.len() == 2 && args[1] == "DELETE" {
                    let allowed_delete = recent_unlock || locked_wipe;
                    if !allowed_delete {
                        return Reply::err(Self::ERR_UNLOCK_REQUIRED);
                    }
                } else if args.len() >= 2 && args[1].eq_ignore_ascii_case("password") {
                    let Some(pw) = pw.filter(|p| p.is_set()) else {
                        return Reply::err(Self::ERR_NO_PASSWORD);
                    };
                    let after_all = split_verb(raw_rest).1;
                    let after_pw_kw = after_all
                        .char_indices()
                        .find(|(_, c)| c.is_whitespace())
                        .map(|(idx, c)| &after_all[idx + c.len_utf8()..])
                        .unwrap_or("");
                    match pw.verify(Some(after_pw_kw)) {
                        PasswordCheck::NotSet => return Reply::err(Self::ERR_NO_PASSWORD),
                        PasswordCheck::Throttled => {
                            return Reply::err(&Self::err_too_many(
                                pw.retry_after_seconds().max(1),
                            ));
                        }
                        PasswordCheck::Wrong => {
                            self.audit(s, "unlock password", 0, "");
                            let wait = pw.retry_after_seconds();
                            return if wait > 0 {
                                Reply::err(&Self::err_too_many(wait))
                            } else {
                                Reply::err(Self::ERR_WRONG_PASSWORD)
                            };
                        }
                        PasswordCheck::Ok => {
                            self.set_stamp(&self.last_no_hello_purge_pw);
                        }
                    }
                } else {
                    return Reply::err(usage);
                }
                let confirm = self.new_purge_token(s, None);
                return Reply::ok(
                    CoreJson::to_string(&PurgeConfirmReply {
                        confirm,
                        rows: None,
                    })
                    .unwrap(),
                );
            }
            "last" => {
                if args.len() == 2
                    && !args[1].is_empty()
                    && args[1].bytes().all(|b| b.is_ascii_digit())
                    && args[1].parse::<i64>().is_err()
                {
                    return Reply::err("Invalid seconds.");
                }
                if args.len() != 2 || !args[1].bytes().all(|b| b.is_ascii_digit()) {
                    return Reply::err(usage);
                }
                let Ok(secs) = args[1].parse::<i64>() else {
                    return Reply::err(usage);
                };
                if !(1..=3650 * 86_400).contains(&secs) {
                    return Reply::err("Invalid seconds.");
                }
                PurgeScope::last(ChronoDuration::seconds(secs))
            }
            "range" => {
                if args.len() != 3 {
                    return Reply::err(usage);
                }
                let (Some(from), Some(to)) = (Self::try_iso(args[1]), Self::try_iso(args[2]))
                else {
                    return Reply::err(usage);
                };
                if from >= to {
                    return Reply::err("Invalid from.");
                }
                PurgeScope::range(from, to)
            }
            "app" => {
                if args.len() < 2 {
                    return Reply::err(usage);
                }
                let app_name = Self::purge_app_name(&args[1..].join(" "));
                if app_name.is_empty() {
                    return Reply::err(usage);
                }
                PurgeScope::for_app(app_name)
            }
            "site" => {
                if args.len() != 2 {
                    return Reply::err(usage);
                }
                let host = Self::purge_site_host(args[1]);
                if EncryptedStore::normalize_site(Some(&host)).is_empty() {
                    return Reply::err(usage);
                }
                PurgeScope::for_site(host)
            }
            "id" => {
                if args.len() != 2 || args[1].len() > 64 {
                    return Reply::err(usage);
                }
                PurgeScope::for_id(args[1])
            }
            _ => return Reply::err(usage),
        };

        let Some(store) = (self.d.store)() else {
            return Reply::err(self.not_open_error());
        };
        let Ok(rows) = store.count_purge(&scope) else {
            return Reply::err(Self::ERR_INTERNAL);
        };
        let confirm = self.new_purge_token(s, Some(scope));
        Reply::ok(
            CoreJson::to_string(&PurgeConfirmReply {
                confirm,
                rows: Some(rows as i32),
            })
            .unwrap(),
        )
    }

    pub const IMAGES_UNREADABLE: &str = "The captures are gone, but some of their images can still be in a file that BetterRecall cannot read. That file also belongs to other captures. BetterRecall deletes it when those are deleted.";

    pub fn images_left_text(images: usize, unreadable: bool) -> String {
        if unreadable && images == 0 {
            return Self::IMAGES_UNREADABLE.to_string();
        }
        let what = if images == 1 {
            "The captures are gone, but 1 of their images is".to_string()
        } else {
            format!("The captures are gone, but {images} of their images are")
        };
        let mut text = format!("{what} still on disk. BetterRecall tries again within the hour and at the next start.");
        if unreadable {
            text.push_str(" Others can still be in a file that BetterRecall cannot read; it is deleted together with the other captures it belongs to.");
        }
        text
    }

    pub fn replays_kept_text(from_that_time: Option<usize>, edition: Edition, build: u32) -> String {
        let one = from_that_time == Some(1);
        let kept = match from_that_time {
            Some(1) => "1 saved replay from that time was kept.".to_string(),
            Some(n) => format!("{n} saved replays from that time were kept."),
            None => "Saved replays were not changed.".to_string(),
        };
        let it = if one { "it" } else { "them" };
        let everything = "use Delete everything, which also deletes your history.";
        let how = match (edition, install_choice(build), from_that_time) {
            (Edition::Full, _, Some(_)) => format!("You can delete {it} on the Replays page."),
            (Edition::Full, _, None) => "If one shows what you deleted, delete it on the Replays page.".to_string(),
            (Edition::Lite, InstallChoice::Both, Some(_)) => {
                format!("To delete {it}, switch to the full BetterRecall and use its Replays page, or {everything}")
            }
            (Edition::Lite, InstallChoice::Both, None) => format!(
                "If one shows what you deleted, switch to the full BetterRecall and delete it on its Replays page, or {everything}"
            ),
            (Edition::Lite, _, Some(_)) => format!("To delete {it}, {everything}"),
            (Edition::Lite, _, None) => format!("If one shows what you deleted, {everything}"),
        };
        format!("{kept} {how}")
    }

    fn tell_replays_kept(&self, scope: &PurgeScope, purged: usize) {
        let count = match (scope.kind.as_str(), scope.from, scope.to) {
            ("last" | "range", Some(from), Some(to)) => {
                let clips = self.d.agent.list_replays();
                match clips.iter().filter(|c| c.overlaps(from, to)).count() {
                    0 => return,
                    n => Some(n),
                }
            }
            ("app" | "site", ..) if purged > 0 && !self.d.agent.list_replays().is_empty() => None,
            _ => return,
        };
        let edition = Edition::parse(&self.settings().inference.edition);
        let text = Self::replays_kept_text(count, edition, win32::windows_build());
        self.d.agent.notify_privacy("Saved replays kept", &text);
    }

    fn unlock(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let keys = &self.d.keys;
        let was_unlocked = self.d.agent.is_unlocked();
        let mut rewrap = false;
        let mut hello_fallback = false;
        let mut passphrase_checked = false;

        let uses_pw = self.uses_password();
        if !uses_pw {
            let _ = keys.reprobe_hello();
        }
        let key_needs = self.key_needs_passphrase();
        let key_prot_setting = self.settings().security.key_protection;
        let require_passphrase = !uses_pw
            && (key_needs
                || (keys.key_loaded()
                    && passphrase_in_effect(
                        keys.protection(),
                        &key_prot_setting,
                        self.hello_missing(),
                    )));

        let passphrase_try = !rest.is_empty()
            && (key_needs
                || (!uses_pw
                    && keys.key_loaded()
                    && keys.protection() == KeyVault::MODE_PASSPHRASE));
        if passphrase_try {
            let pass_wait = keys.passphrase_retry_after_seconds();
            if pass_wait > 0 {
                return Reply::err(&Self::err_too_many(pass_wait));
            }
        }
        if !rest.is_empty()
            && (key_needs || (!uses_pw && (!self.hello_missing() || !self.password_is_set())))
            && keys.would_set_passphrase()
            && !KeyVault::valid_new_passphrase(rest)
        {
            return Reply::err(Self::ERR_PASSPHRASE_RULE);
        }

        if key_needs {
            if !rest.is_empty() {
                if let Err(reply) = self.take_passphrase(rest) {
                    return reply;
                }
                self.d.agent.open_store_now();
                if self.d.agent.read_gate_locks() != s.gate_locks {
                    Log::info("unlock passphrase: BetterRecall was locked meanwhile and stays locked");
                    return Self::unlock_reply(false, None);
                }
                passphrase_checked = true;
                if uses_pw {
                    return self.open_verified(s, "unlock passphrase");
                }
            }
        } else if uses_pw && !(rest.is_empty() && !br_contracts::developer::effective_require_unlock(&self.settings())) {
            let check = self
                .d
                .password
                .as_ref()
                .map_or(PasswordCheck::NotSet, |pw| pw.verify(Some(rest)));
            match check {
                PasswordCheck::NotSet => {
                    Log::warn(
                        "unlock password file missing or damaged: trying Windows Hello instead",
                    );
                    let _ = keys.reprobe_hello();
                    hello_fallback = true;
                }
                PasswordCheck::Throttled => {
                    let wait = self
                        .d
                        .password
                        .as_ref()
                        .map_or(1, |p| p.retry_after_seconds().max(1));
                    return Reply::err(&Self::err_too_many(wait));
                }
                PasswordCheck::Wrong => {
                    self.audit(s, "unlock password", 0, "");
                    let wait = self
                        .d
                        .password
                        .as_ref()
                        .map_or(0, |p| p.retry_after_seconds());
                    return if wait > 0 {
                        Reply::err(&Self::err_too_many(wait))
                    } else {
                        Reply::err(Self::ERR_WRONG_PASSWORD)
                    };
                }
                PasswordCheck::Ok => {}
            }
            if !hello_fallback {
                self.set_stamp(&self.last_identity);
                return self.open_verified(s, "unlock password");
            }
        } else if !rest.is_empty() && keys.key_loaded() {
            if keys.protection() == KeyVault::MODE_PASSPHRASE {
                if let Err(reply) = self.take_passphrase(rest) {
                    return reply;
                }
                passphrase_checked = true;
            } else {
                rewrap = key_prot_setting == KeyVault::MODE_PASSPHRASE;
            }
        }

        // PRIVACY: with "Require unlock" off the agent answers without asking anybody, so that is no identity check.
        let asks_hello = br_contracts::developer::effective_require_unlock(&self.settings());
        let hello_res = self.d.agent.unlock_detailed(ct);
        if !hello_res.is_verified() {
            if hello_fallback {
                return Reply::err(Self::ERR_NO_PASSWORD);
            }
            if hello_res.is_unavailable() {
                keys.set_hello_unavailable();
            }
            if (br_contracts::developer::effective_require_unlock(&self.settings())
                || key_needs
                || (rest.is_empty() && !keys.key_loaded()))
                && (self.hello_missing() || hello_res.is_unavailable())
            {
                return self.hello_missing_unlock(s, rest, passphrase_checked, hello_res);
            }
            return Reply::err(hello_result_error(hello_res));
        }

        if rewrap && let Err(reply) = self.take_passphrase(rest) {
            return reply;
        }
        if hello_fallback {
            self.audit(s, "unlock hello (no password file)", 1, "");
        }
        self.unlocked_with_recovery.store(false, Ordering::Release);
        self.set_stamp(&self.last_unlock);
        if asks_hello {
            self.set_stamp(&self.last_identity);
        }

        if (key_needs || require_passphrase) && rest.is_empty() {
            if !was_unlocked && self.d.agent.is_unlocked() {
                self.d.agent.lock();
                self.set_stamp(&self.last_unlock);
            }
            return Self::unlock_reply(false, None);
        }
        let until = self.d.agent.get_status().unlocked_until;
        Self::unlock_reply(true, until)
    }

    fn hello_missing_unlock(
        &self,
        s: &ClientSession,
        rest: &str,
        passphrase_checked: bool,
        hello_res: HelloVerifyResult,
    ) -> Reply {
        if passphrase_checked {
            return self.open_verified(s, "unlock passphrase");
        }
        let pw = self.d.password.as_deref();
        let pw_set = pw.is_some_and(UnlockPassword::is_set);
        if rest.is_empty() {
            self.set_stamp(&self.last_no_hello_purge);
            return if pw_set {
                Reply::err(Self::ERR_HELLO_MISSING)
            } else {
                match hello_res {
                    HelloVerifyResult::DisabledByPolicy => {
                        Reply::err(Self::ERR_HELLO_DISABLED_BY_POLICY)
                    }
                    HelloVerifyResult::DeviceNotPresent
                    | HelloVerifyResult::NotConfiguredForUser => {
                        Reply::err(Self::ERR_HELLO_NOT_CONFIGURED)
                    }
                    _ => Reply::err(Self::ERR_NO_PASSWORD),
                }
            };
        }
        if !pw_set
            && !self.uses_password()
            && self.d.keys.key_loaded()
            && self.d.keys.would_set_passphrase()
        {
            if let Err(reply) = self.take_passphrase(rest) {
                self.audit(s, "unlock passphrase (new)", 0, "");
                return reply;
            }
            return self.open_verified(s, "unlock passphrase (new, no Hello)");
        }
        let Some(pw) = pw.filter(|p| p.is_set()) else {
            return Reply::err(Self::ERR_NO_PASSWORD);
        };
        match pw.verify(Some(rest)) {
            PasswordCheck::NotSet => return Reply::err(Self::ERR_NO_PASSWORD),
            PasswordCheck::Throttled => {
                return Reply::err(&Self::err_too_many(pw.retry_after_seconds().max(1)));
            }
            PasswordCheck::Wrong => {
                self.audit(s, "unlock password", 0, "");
                let wait = pw.retry_after_seconds();
                return if wait > 0 {
                    Reply::err(&Self::err_too_many(wait))
                } else {
                    Reply::err(Self::ERR_WRONG_PASSWORD)
                };
            }
            PasswordCheck::Ok => {}
        }
        self.set_stamp(&self.last_identity);
        self.open_verified(s, "unlock password (no Hello)")
    }

    fn unlock_reply(unlocked: bool, until: Option<DateTime<Utc>>) -> Reply {
        Reply::ok(CoreJson::to_string(&UnlockReply { unlocked, until }).unwrap())
    }

    fn open_verified(&self, s: &ClientSession, what: &str) -> Reply {
        if !self.d.agent.open_read_gate_since(s.gate_locks) {
            Log::info(&format!("{what}: BetterRecall was locked meanwhile and stays locked"));
            return Self::unlock_reply(false, None);
        }
        self.unlocked_with_recovery.store(false, Ordering::Release);
        self.set_stamp(&self.last_unlock);
        self.audit(s, what, 1, "");
        let until = self.d.agent.get_status().unlocked_until;
        Self::unlock_reply(true, until)
    }

    fn password_verb(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let pw = self.d.password.as_deref();
        let (sub, json) = split_verb(rest);
        match sub.to_ascii_lowercase().as_str() {
            "setup" if !json.is_empty() => self.password_setup(s, json),
            "reset" if !json.is_empty() => self.password_reset(s, json, ct),
            "" if json.is_empty() => Reply::ok(
                CoreJson::to_string(&br_contracts::PasswordStatus {
                    set: pw.is_some_and(UnlockPassword::is_set),
                    hello_available: self.d.keys.hello_available(),
                    retry_after_s: pw.map_or(0, UnlockPassword::retry_after_seconds),
                })
                .unwrap(),
            ),
            "set" | "clear" if !json.is_empty() => {
                let Some(pw) = pw else {
                    return Reply::err(Self::ERR_NO_PASSWORD);
                };
                let Ok(root) = serde_json::from_str::<Value>(json) else {
                    return Reply::err(Self::ERR_JSON);
                };
                if !root.is_object() {
                    return Reply::err(Self::ERR_JSON);
                }
                let clear = sub.eq_ignore_ascii_case("clear");
                if pw.is_set() {
                    match pw.verify(json_str(&root, "current")) {
                        PasswordCheck::Throttled => {
                            return Reply::err(&Self::err_too_many(
                                pw.retry_after_seconds().max(1),
                            ));
                        }
                        PasswordCheck::Wrong => {
                            self.audit(
                                s,
                                if clear {
                                    "password clear"
                                } else {
                                    "password set"
                                },
                                0,
                                "",
                            );
                            let wait = pw.retry_after_seconds();
                            return if wait > 0 {
                                Reply::err(&Self::err_too_many(wait))
                            } else {
                                Reply::err(Self::ERR_WRONG_PASSWORD)
                            };
                        }
                        PasswordCheck::Ok | PasswordCheck::NotSet => {}
                    }
                } else if clear {
                    return Reply::err(Self::ERR_NO_PASSWORD);
                } else if br_contracts::developer::effective_require_unlock(&self.settings())
                    && !self.d.agent.is_unlocked()
                    && (self.d.keys.hello_available() || !self.d.keys.hello_checked())
                {
                    return Reply::err(Self::ERR_UNLOCK_REQUIRED);
                }

                if clear {
                    let in_use = self.uses_password();
                    if in_use && !self.hello_missing() {
                        return Reply::err(Self::ERR_PASSWORD_IN_USE);
                    }
                    if let Err(e) = pw.clear() {
                        Log::warn_err("password clear failed", &e.to_string());
                        self.audit(s, "password clear", 0, "");
                        return Reply::err(Self::ERR_PASSWORD_REMOVE);
                    }
                    self.audit(s, "password clear", 1, "");
                    if in_use
                        && let Some(err) = self.d.settings.try_update(
                            &serde_json::json!({ "security": { "unlockMethod": "hello" } }),
                        )
                    {
                        Log::warn(&format!("password clear: unlock method not reset: {err}"));
                    }
                    return Reply::ok("null".to_string());
                }
                let Some(next) = json_str(&root, "new") else {
                    return Reply::err(Self::ERR_PASSWORD_RULE);
                };
                if !UnlockPassword::valid_new(next) {
                    return Reply::err(Self::ERR_PASSWORD_RULE);
                }
                if let Err(e) = pw.set(next) {
                    Log::warn_err("password set failed", &e.to_string());
                    self.audit(s, "password set", 0, "");
                    return Reply::err(Self::ERR_PASSWORD_SAVE);
                }
                self.audit(s, "password set", 1, "");
                Reply::ok("null".to_string())
            }
            _ => Reply::err(Self::USAGE_PASSWORD),
        }
    }

    fn password_setup(&self, s: &ClientSession, json: &str) -> Reply {
        let Some(pw) = self.d.password.as_deref() else {
            return Reply::err(Self::ERR_NO_PASSWORD);
        };
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        if pw.is_set() {
            return Reply::err(Self::ERR_PASSWORD_ALREADY_SET);
        }
        if !self.hello_missing() {
            return Reply::err(Self::ERR_SETUP_NOT_NEEDED);
        }
        let Some(next) = json_str(&root, "new").filter(|n| UnlockPassword::valid_new(n)) else {
            return Reply::err(Self::ERR_PASSWORD_RULE);
        };
        if let Err(e) = pw.set(next) {
            Log::warn_err("password setup failed", &e.to_string());
            self.audit(s, "password setup", 0, "");
            return Reply::err(Self::ERR_PASSWORD_SAVE);
        }
        self.audit(s, "password setup", 1, "");
        if let Some(err) = self
            .d
            .settings
            .try_update(&serde_json::json!({ "security": { "unlockMethod": "password" } }))
        {
            Log::warn(&format!(
                "password setup: unlock method not switched: {err}"
            ));
        }
        self.finish_password_unlock(s, "unlock password (setup)")
    }

    fn password_reset(&self, s: &ClientSession, json: &str, ct: &CancelToken) -> Reply {
        let Some(pw) = self.d.password.as_deref() else {
            return Reply::err(Self::ERR_NO_PASSWORD);
        };
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        let Some(next) = json_str(&root, "new").filter(|n| UnlockPassword::valid_new(n)) else {
            return Reply::err(Self::ERR_PASSWORD_RULE);
        };
        let keys = &self.d.keys;
        let by_code = json_str(&root, "code");
        if let Some(code) = by_code {
            match keys.has_recovery_code() {
                Ok(true) => {}
                Ok(false) => return Reply::err(Self::ERR_NO_RECOVERY_CODE),
                Err(e) => return Self::key_file_error("password reset: recovery code check failed", &e),
            }
            let wait = keys.recovery_retry_after_seconds();
            if wait > 0 {
                return Reply::err(&Self::err_too_many(wait));
            }
            match keys.check_recovery_code(code) {
                Ok(true) => {}
                Ok(false) => {
                    self.audit(s, "password reset", 0, "");
                    let after = keys.recovery_retry_after_seconds();
                    return if after > 0 {
                        Reply::err(&Self::err_too_many(after))
                    } else {
                        Reply::err(Self::ERR_WRONG_RECOVERY_CODE)
                    };
                }
                Err(e) => {
                    self.audit(s, "password reset", 0, "");
                    return Self::key_file_error("password reset: recovery code check failed", &e);
                }
            }
        } else {
            if !keys.hello_available() {
                return Reply::err(Self::ERR_HELLO_NOT_CONFIGURED);
            }
            let res = self.d.agent.verify_user(ct);
            if !res.is_verified() {
                self.audit(s, "password reset", 0, "");
                return Reply::err(hello_result_error(res));
            }
        }
        if let Err(e) = pw.set(next) {
            Log::warn_err("password reset failed", &e.to_string());
            self.audit(s, "password reset", 0, "");
            return Reply::err(Self::ERR_PASSWORD_SAVE);
        }
        self.audit(
            s,
            if by_code.is_some() {
                "password reset (recovery code)"
            } else {
                "password reset (Windows Hello)"
            },
            1,
            "",
        );
        self.finish_password_unlock(s, "unlock password (reset)")
    }

    fn finish_password_unlock(&self, s: &ClientSession, what: &str) -> Reply {
        if self.key_needs_passphrase() || !self.d.keys.key_loaded() {
            return Self::unlock_reply(false, None);
        }
        self.open_verified(s, what)
    }

    fn passphrase_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        let (sub, json) = split_verb(rest);
        let sub_lc = sub.to_ascii_lowercase();
        if (sub_lc != "verify" && sub_lc != "rescue") || json.is_empty() {
            return Reply::err(Self::USAGE_PASSPHRASE);
        }
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        if !root.is_object() {
            return Reply::err(Self::ERR_JSON);
        }
        let Some(pass) = json_str(&root, "passphrase") else {
            return Reply::err(Self::USAGE_PASSPHRASE);
        };
        let keys = &self.d.keys;
        if sub_lc == "rescue" {
            if let Some(locked) = self.lock_error_for(s) {
                return Reply::err(locked);
            }
            if !keys.key_loaded() {
                return Reply::err(Self::ERR_NOT_OPEN);
            }
            // PRIVACY: a new passphrase can shut the owner out, so it needs the presence check; only a key the TPM refuses to give back may be saved without one, and only when no unlock password could be asked, because the user can delete a named TPM key.
            if (self.password_is_set() || !keys.tpm_key_lost()) && !self.fresh_presence() {
                return Reply::err(Self::ERR_PRESENCE_REQUIRED);
            }
            // PRIVACY: this sets the first passphrase only; replacing one goes through settings set, which asks for the old passphrase.
            if keys.protection() == KeyVault::MODE_PASSPHRASE {
                return Reply::err(Self::ERR_PASSPHRASE_NEEDED);
            }
            if !KeyVault::valid_new_passphrase(pass) {
                return Reply::err(Self::ERR_PASSPHRASE_RULE);
            }
            if let Err(e) = keys.rewrap_to_passphrase(pass) {
                self.audit(s, "passphrase rescue", 0, "");
                return Self::key_file_error("passphrase rescue failed", &e);
            }
            let patch = serde_json::json!({ "security": { "keyProtection": "passphrase" } });
            if let Some(e) = self.d.settings.try_update(&patch) {
                Log::warn_err("passphrase rescue: keyProtection not saved", &e);
            }
            self.d.agent.on_warnings_changed();
            self.audit(s, "passphrase rescue", 1, "");
            return Reply::ok("null".to_string());
        }

        let wait = keys.passphrase_retry_after_seconds();
        if wait > 0 {
            return Reply::err(&Self::err_too_many(wait));
        }
        if !keys.key_loaded() {
            return Reply::err(Self::ERR_NOT_OPEN);
        }
        if keys.protection() != KeyVault::MODE_PASSPHRASE {
            return Reply::ok("null".to_string());
        }
        // LOCK: read before the slow check, so a lock while it runs ends the permission it gives.
        let epoch = self.pipe_lock_epoch.load(Ordering::SeqCst);
        if let Err(reply) = self.take_passphrase(pass) {
            self.audit(s, "unlock passphrase", 0, "");
            let after = keys.passphrase_retry_after_seconds();
            return if after > 0 { Reply::err(&Self::err_too_many(after)) } else { reply };
        }
        // PRIVACY: the typed passphrase confirms one change of the key protection to the value named with it, once, within 60 seconds.
        if let Some(to) = json_str(&root, "keyProtection") {
            *self.leave_passphrase.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(LeavePassphrase { to: to.to_string(), at: self.monotonic_now(), epoch });
        }
        self.audit(s, "unlock passphrase", 1, "");
        Reply::ok("null".to_string())
    }

    fn take_passphrase(&self, passphrase: &str) -> Result<(), Reply> {
        match self.d.keys.try_unlock_with_passphrase(passphrase) {
            Ok(true) => Ok(()),
            Ok(false) => Err(Reply::err(Self::ERR_WRONG_PASSPHRASE)),
            Err(e) => Err(Self::key_file_error("passphrase unlock failed", &e)),
        }
    }

    fn key_file_error(what: &str, e: &CryptoError) -> Reply {
        Log::warn_err(what, &e.to_string());
        Reply::err(match e {
            CryptoError::EarlierKey => Self::ERR_EARLIER_RECOVERY_CODE,
            CryptoError::Io(e) if Self::disk_full(e) => Self::ERR_KEY_FILE_WRITE,
            CryptoError::Io(e) if e.kind() == std::io::ErrorKind::Other => Self::ERR_INTERNAL,
            CryptoError::Io(_) => Self::ERR_RECOVERY_BUSY,
            _ => Self::ERR_INTERNAL,
        })
    }

    fn recovery_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        let keys = &self.d.keys;
        let (sub, arg) = split_verb(rest);
        match sub.to_ascii_lowercase().as_str() {
            "" if arg.is_empty() => match keys.has_recovery_code() {
                Ok(set) => Reply::ok(
                    CoreJson::to_string(&RecoveryStatus {
                        set,
                        retry_after_s: keys.recovery_retry_after_seconds(),
                    })
                    .unwrap(),
                ),
                Err(e) => Self::key_file_error("recovery status not read", &e),
            },
            "create" if arg.is_empty() => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if !keys.key_loaded() {
                    return Reply::err(Self::ERR_NOT_OPEN);
                }
                match keys.create_recovery_code() {
                    Ok(code) => {
                        self.audit(s, "recovery create", 1, "");
                        Reply::ok(CoreJson::to_string(&RecoveryCodeReply { code }).unwrap())
                    }
                    Err(e) => {
                        Log::warn_err("recovery create failed", &e.to_string());
                        self.audit(s, "recovery create", 0, "");
                        Reply::err(Self::ERR_INTERNAL)
                    }
                }
            }
            "remove" if arg.is_empty() => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                match keys.remove_recovery_code() {
                    Ok(()) => {
                        self.audit(s, "recovery remove", 1, "");
                        Reply::ok("null".to_string())
                    }
                    Err(e) => {
                        Log::warn_err("recovery remove failed", &e.to_string());
                        self.audit(s, "recovery remove", 0, "");
                        Reply::err(Self::ERR_INTERNAL)
                    }
                }
            }
            "unlock" if !arg.is_empty() => {
                let Ok(root) = serde_json::from_str::<Value>(arg) else {
                    return Reply::err(Self::ERR_JSON);
                };
                if !root.is_object() {
                    return Reply::err(Self::ERR_JSON);
                }
                let Some(code) = json_str(&root, "code") else {
                    return Reply::err(Self::USAGE_RECOVERY);
                };
                match keys.has_recovery_code() {
                    Ok(true) => {}
                    Ok(false) => return Reply::err(Self::ERR_NO_RECOVERY_CODE),
                    Err(e) => return Self::key_file_error("recovery unlock failed", &e),
                }
                let wait = keys.recovery_retry_after_seconds();
                if wait > 0 {
                    return Reply::err(&Self::err_too_many(wait));
                }
                match keys.unlock_with_recovery_code(code) {
                    Ok(true) => {
                        self.d.agent.on_key_recovered();
                        let reply = self.open_verified(s, "recovery unlock");
                        self.unlocked_with_recovery.store(true, Ordering::Release);
                        reply
                    }
                    Ok(false) => {
                        self.audit(s, "recovery unlock", 0, "");
                        let after = keys.recovery_retry_after_seconds();
                        if after > 0 {
                            Reply::err(&Self::err_too_many(after))
                        } else {
                            Reply::err(Self::ERR_WRONG_RECOVERY_CODE)
                        }
                    }
                    Err(e) => {
                        self.audit(s, "recovery unlock", 0, "");
                        Self::key_file_error("recovery unlock failed", &e)
                    }
                }
            }
            _ => Reply::err(Self::USAGE_RECOVERY),
        }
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
        if args.len() != 2 || !args[0].eq_ignore_ascii_case("dismiss") {
            return Reply::err(Self::USAGE_NOTICE);
        }
        if args[1] == "key-protection-dpapi" {
            self.d.keys.dismiss_dpapi_fallback_notice();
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

    fn ai_state(&self) -> AiStatus {
        let a = self.settings().ai;
        let usage = if !self.is_locked(PipeKind::Ui) {
            (self.d.store)().map(|st| AiBudget::usage(&st, &a, self.now()))
        } else {
            None
        };
        let endpoint = AiDefaults::effective_endpoint(&a);
        let local = ProviderHttp::is_loopback(&endpoint);
        AiStatus {
            enabled: a.enabled,
            key_set: self.d.ai_key.as_ref().is_some_and(|k| k.read(&a).is_some()),
            provider: a.provider.clone(),
            model: AiDefaults::effective_model(&a),
            endpoint,
            usage,
            local,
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

    // PRIVACY: only a check made by the agent can prove that a model runs on this PC. An answer that it runs elsewhere takes the mark away here, and the settings window asks about it on Save.
    fn note_local_model(&self, p: &crate::ai::local_ai::LocalProbe) {
        {
            let of_server = AiDefaults::checked_mark("", &p.endpoint);
            let mut proven = self.proven_local.lock().unwrap_or_else(|e| e.into_inner());
            proven.retain(|m| !m.ends_with(&of_server));
            for m in p.models.iter().filter(|m| m.runs_here) {
                proven.insert(AiDefaults::checked_mark(&m.id, &p.endpoint));
                if let Some(short) = m.id.strip_suffix(":latest").filter(|s| p.listed(s).is_some_and(|l| l.id == m.id)) {
                    proven.insert(AiDefaults::checked_mark(short, &p.endpoint));
                }
            }
        }
        let ai = self.d.settings.current().ai.clone();
        let mark = AiDefaults::checked_mark(&ai.model, &p.endpoint);
        if !AiDefaults::is_local(&ai)
            || ai.model.trim().is_empty()
            || mark != AiDefaults::checked_mark(&ai.model, &AiDefaults::effective_endpoint(&ai))
        {
            return;
        }
        let mark = match p.listed(&ai.model) {
            Some(m) if m.leaves_pc => String::new(),
            Some(m) if m.runs_here => mark,
            _ => AiDefaults::unconfirmed_mark(&ai.model, &p.endpoint),
        };
        if mark != ai.local_checked_model
            && self.d.settings.try_update(&serde_json::json!({ "ai": { "localCheckedModel": mark } })).is_none()
        {
            self.confirm_guarded(&self.settings(), &[br_contracts::LOCAL_CHECKED_MODEL]);
        }
    }

    fn proven_local(&self, s: &Settings) -> bool {
        self.proven_local.lock().unwrap_or_else(|e| e.into_inner()).contains(&s.ai.local_checked_model)
    }

    fn ai_verb(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let (sub, tail) = split_verb(rest);
        match sub.to_ascii_lowercase().as_str() {
            "" if tail.is_empty() => Reply::ok(CoreJson::to_string(&self.ai_state()).unwrap()),
            "setkey" if !tail.is_empty() => {
                let Some(ref store) = self.d.ai_key else {
                    return Reply::err(Self::ERR_AI_OFF);
                };
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if !ApiKeyStore::valid(Some(tail)) {
                    return Reply::err(Self::ERR_API_KEY_RULE);
                }
                if store.set(tail, &self.settings().ai).is_err() {
                    return Reply::err(Self::ERR_INTERNAL);
                }
                self.audit(s, "ai setkey", 1, "");
                Reply::ok(CoreJson::to_string(&self.ai_state()).unwrap())
            }
            "clearkey" if tail.is_empty() => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if let Some(ref store) = self.d.ai_key
                    && let Err(e) = store.clear()
                {
                    Log::warn_err("ai clearkey failed", &e.to_string());
                    self.audit(s, "ai clearkey", 0, "");
                    return Reply::err(Self::ERR_API_KEY_REMOVE);
                }
                self.audit(s, "ai clearkey", 1, "");
                Reply::ok(CoreJson::to_string(&self.ai_state()).unwrap())
            }
            "probe" => {
                let ai = self.live().ai;
                let (tail, typed_key) = match tail.split_once(char::is_whitespace) {
                    Some((t, k)) if !k.trim().is_empty() => (t, Some(k.trim())),
                    _ => (tail, None),
                };
                if typed_key.is_some_and(|k| !ApiKeyStore::valid(Some(k))) {
                    return Reply::err(Self::ERR_API_KEY_RULE);
                }
                let endpoint = if tail.is_empty() {
                    AiDefaults::effective_endpoint(&ai)
                } else if let Ok(port) = tail.parse::<u16>() {
                    crate::ai::local_ai::endpoint_for_port(port)
                } else {
                    tail.to_string()
                };
                let configured = crate::ai::local_ai::base_of(&AiDefaults::effective_endpoint(&ai));
                let key = if let Some(k) = typed_key {
                    Some(k.to_string())
                } else if ai.provider == AiDefaults::LOCAL
                    && crate::ai::local_ai::base_of(&endpoint).eq_ignore_ascii_case(&configured)
                {
                    self.d.ai_key.as_ref().and_then(|k| k.read(&ai))
                } else {
                    None
                };
                match crate::ai::local_ai::probe(&crate::ai::UreqTransport, &endpoint, key.as_deref(), ct) {
                    Ok(p) => {
                        self.note_local_model(&p);
                        Reply::ok(serde_json::to_string(&p).unwrap_or_default())
                    }
                    Err(e) => Reply::err(e.message()),
                }
            }
            "detect" if tail.is_empty() => {
                let found: Vec<Value> = crate::ai::local_ai::detect(&crate::ai::UreqTransport, ct)
                    .into_iter()
                    .inspect(|(_, _, r)| {
                        if let Ok(p) = r {
                            self.note_local_model(p);
                        }
                    })
                    .map(|(port, name, r)| match r {
                        Ok(p) => serde_json::json!({ "port": port, "preset": name, "found": true, "probe": p }),
                        Err(e) => serde_json::json!({ "port": port, "preset": name, "found": false, "error": e.message() }),
                    })
                    .collect();
                Reply::ok(Value::Array(found).to_string())
            }
            "ruleassist-preview" if !tail.is_empty() => {
                let ai = self.live().ai;
                let (_, red) = match self.rule_assist_prep(&ai, tail) {
                    Ok(x) => x,
                    Err(e) => return Reply::err(e),
                };
                Reply::ok(
                    serde_json::json!({
                        "provider": ai.provider,
                        "system": crate::ai::rule_assist::SYSTEM_PROMPT_SUMMARY,
                        "docsVersion": crate::ai::rule_assist::docs_version(),
                        "rule": red.text,
                        "redacted": red.count,
                        "userFolderHidden": red.hides_user_folder(),
                        "message": crate::ai::rule_assist::user_message(&red),
                    })
                    .to_string(),
                )
            }
            "ruleassist-send" if !tail.is_empty() => {
                let stop = self.ai_request(ct);
                let ai = self.live().ai;
                let (name, red) = match self.rule_assist_prep(&ai, tail) {
                    Ok(x) => x,
                    Err(e) => return Reply::err(e),
                };
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if !AiDefaults::key_optional(&ai.provider)
                    && self.d.ai_key.as_ref().and_then(|k| k.read(&ai)).is_none()
                {
                    return Reply::err(Self::ERR_NO_API_KEY);
                }
                let Some(ref chat) = self.chat else {
                    return Reply::err(Self::ERR_AI_OFF);
                };
                let message = crate::ai::rule_assist::user_message(&red);
                let answer =
                    chat.complete_once(&crate::ai::rule_assist::system_text(), &message, &stop.token());
                let provider = ai.provider.clone();
                match answer {
                    Ok(text) => {
                        let text = crate::ai::rule_assist::strip_fences(&text);
                        let back = red.restore(&text);
                        self.audit(s, &format!("ai ruleassist {provider} {}", Self::audit_rule_name(&name)), 1, "");
                        Reply::ok(
                            serde_json::json!({
                                "text": back.text,
                                "dropped": back.dropped,
                                "invented": back.invented,
                                "question": text.trim_start().starts_with("QUESTION:"),
                            })
                            .to_string(),
                        )
                    }
                    Err(f) => {
                        self.audit(s, &format!("ai ruleassist {provider} {}", Self::audit_rule_name(&name)), 0, "");
                        Reply::err(&f.message)
                    }
                }
            }
            "ruleassist-result" if !tail.is_empty() => {
                let Ok(v) = serde_json::from_str::<Value>(tail) else {
                    return Reply::err(Self::USAGE_AI);
                };
                let name = v.get("name").and_then(Value::as_str).unwrap_or("");
                let accepted = v.get("accepted").and_then(Value::as_bool).unwrap_or(false);
                let provider = self.live().ai.provider;
                let verb = if accepted { "accepted" } else { "discarded" };
                self.audit(s, &format!("ai ruleassist {verb} {provider} {}", Self::audit_rule_name(name)), i32::from(accepted), "");
                Reply::ok("null".to_string())
            }
            _ => Reply::err(Self::USAGE_AI),
        }
    }

    fn audit_rule_name(name: &str) -> String {
        name.chars()
            .filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c))
            .take(64)
            .collect()
    }

    fn rule_assist_prep(
        &self,
        ai: &br_contracts::AiSettings,
        tail: &str,
    ) -> Result<(String, crate::ai::rule_assist::Redacted), &'static str> {
        if !AiDefaults::rule_assist_on(ai) {
            return Err(Self::ERR_RULE_ASSIST_OFF);
        }
        if !self.settings().gate.enabled {
            return Err(Self::ERR_RULE_ASSIST_GATE_OFF);
        }
        let Ok(v) = serde_json::from_str::<Value>(tail) else {
            return Err(Self::USAGE_AI);
        };
        let rule = v.get("rule").and_then(Value::as_str).unwrap_or("");
        let name = v.get("name").and_then(Value::as_str).unwrap_or("");
        let request = v.get("request").and_then(Value::as_str).unwrap_or("").trim();
        if request.is_empty()
            || rule.len() > crate::ai::rule_assist::MAX_RULE_CHARS
            || request.len() > crate::ai::rule_assist::MAX_REQUEST_CHARS
        {
            return Err(Self::ERR_RULE_ASSIST_SIZE);
        }
        let red = crate::ai::rule_assist::redact_for_send(
            name,
            rule,
            request,
            AiDefaults::rule_placeholders(ai),
            &crate::ai::BasicTextRedactor,
        );
        Ok((name.to_string(), red))
    }

    fn describe(&self, s: &mut ClientSession, args: &[&str], ct: &CancelToken) -> Reply {
        if args.len() != 2 {
            return Reply::err(Self::USAGE_DESCRIBE);
        }
        let stop = self.ai_request(ct);
        let ai = self.live().ai;
        let (Some(ai_key), Some(describer)) = (self.d.ai_key.as_ref(), self.d.describer.as_ref())
        else {
            return Reply::err(Self::ERR_AI_OFF);
        };
        if !ai.enabled {
            return Reply::err(Self::ERR_AI_OFF);
        }
        if !AiDefaults::sends_images(&ai) {
            return Reply::err(Self::ERR_LOCAL_NO_VISION);
        }
        let key_needed = !AiDefaults::key_optional(&ai.provider);
        let now = self.now();
        let mono = self.monotonic_now();
        let mut all_tickets = self
            .describe_tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tickets = all_tickets.entry(s.id).or_default();
        tickets.retain(|_, v| v.expires > mono);
        drop(all_tickets);

        match args[0].to_ascii_lowercase().as_str() {
            "preview" => {
                if key_needed && ai_key.read(&ai).is_none() {
                    return Reply::err(Self::ERR_NO_API_KEY);
                }
                let epoch = self.describe_epoch.load(Ordering::Acquire);
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                let Some(store) = (self.d.store)() else {
                    return Reply::err(self.not_open_error());
                };
                let id = args[1];
                let mut img = store.get_keyframe(id).ok().flatten();
                if img
                    .as_ref()
                    .is_some_and(|kf| !Self::SENDABLE_MIMES.contains(&kf.mime.as_str()))
                {
                    if let Some(ref mut kf) = img {
                        kf.bytes.zeroize();
                    }
                    img = self.d.thumbnailer.get_thumb(id, 1280, ct);
                }
                let Some(img) = img else {
                    return Reply::err(Self::ERR_NO_IMAGE);
                };
                let outgoing = OutgoingImage {
                    bytes: img.bytes,
                    mime: img.mime,
                    width: img.width,
                    height: img.height,
                    redacted: false,
                };
                let redactor: &dyn DescribeRedactor =
                    self.d.redactor.as_deref().unwrap_or(&PassThroughRedactor);
                let redaction = RedactionLevel::of(&self.live().privacy);
                let outgoing = match redactor.redact(id, outgoing, ct) {
                    Ok(o) => o,
                    Err(DescribeError::Message(msg)) => {
                        self.audit(s, "describe preview", 0, "");
                        return Reply::err(&msg);
                    }
                    Err(e) => {
                        self.audit(s, "describe preview", 0, "");
                        return Reply::err(&e.to_string());
                    }
                };
                if let Some(locked) = self.lock_error_for(s) {
                    let mut outgoing = outgoing;
                    outgoing.bytes.zeroize();
                    return Reply::err(locked);
                }
                let mut all_tickets = self
                    .describe_tickets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if self.describe_epoch.load(Ordering::Acquire) != epoch {
                    drop(all_tickets);
                    let mut outgoing = outgoing;
                    outgoing.bytes.zeroize();
                    return Reply::err(self.lock_error_for(s).unwrap_or(Self::ERR_LOCKED));
                }
                let tickets = all_tickets.entry(s.id).or_default();
                while tickets.len() >= 4 {
                    if let Some(oldest_k) = tickets
                        .iter()
                        .min_by_key(|(_, v)| v.expires)
                        .map(|(k, _)| k.clone())
                    {
                        tickets.remove(&oldest_k);
                    }
                }
                let mut tok_bytes = [0u8; 16];
                win32::fill_random(&mut tok_bytes);
                let token = hex_lower(&tok_bytes);
                let endpoint = AiDefaults::effective_endpoint(&ai);
                let model = AiDefaults::effective_model(&ai);
                let preview = DescribePreview {
                    token: token.clone(),
                    provider: ai.provider.clone(),
                    model: model.clone(),
                    endpoint: endpoint.clone(),
                    mime: outgoing.mime.clone(),
                    width: outgoing.width,
                    height: outgoing.height,
                    redacted: outgoing.redacted,
                    redaction,
                    bytes: outgoing.bytes.clone(),
                };
                tickets.insert(
                    token.clone(),
                    DescribeTicket {
                        capture_id: id.to_string(),
                        image: outgoing,
                        expires: mono + Self::DESCRIBE_TICKET_TTL,
                        drop_at: Instant::now()
                            + Self::DESCRIBE_TICKET_TTL
                            + Duration::from_secs(1),
                        provider: ai.provider,
                        endpoint,
                        model,
                    },
                );
                drop(all_tickets);
                ensure_describe_sweeper(&self.describe_tickets, &self.describe_sweeper);
                self.audit(s, "describe preview", 1, "");
                let mut preview = preview;
                let reply = Reply::ok_wiped(CoreJson::to_string(&preview).unwrap());
                preview.bytes.zeroize();
                reply
            }
            "send" => {
                let taken = self
                    .describe_tickets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(&s.id)
                    .and_then(|t| t.remove(args[1]));
                let Some(ticket) = taken else {
                    return Reply::err(Self::ERR_TOKEN);
                };
                if ticket.expires <= mono {
                    return Reply::err(Self::ERR_TOKEN);
                }
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if !ticket.matches(&ai) {
                    return Reply::err(Self::ERR_DESCRIBE_CHANGED);
                }
                let key = ai_key.read(&ai);
                if key_needed && key.is_none() {
                    return Reply::err(Self::ERR_NO_API_KEY);
                }
                let verb = format!("describe {}", ai.provider);
                let sha = hex_lower(&Sha256::digest(&ticket.image.bytes));
                let Some(store) = (self.d.store)() else {
                    return Reply::err(self.not_open_error());
                };
                if store.get(&ticket.capture_id).ok().flatten().is_none() {
                    return Reply::err(Self::ERR_NOT_FOUND);
                }
                if let Some(over) = AiBudget::check(&AiBudget::usage(&store, &ai, now)) {
                    return Reply::err(&over.message);
                }
                match describer.describe(&ai, key.as_deref(), &ticket.image, &stop.token()) {
                    Ok(result) => {
                        let _ = store.add_ai_usage(&AiBudget::today(now), 1, 0);
                        self.audit(s, &verb, 1, &sha);
                        Reply::ok(CoreJson::to_string(&result).unwrap())
                    }
                    Err(DescribeError::Message(msg)) => {
                        self.audit(s, &verb, 0, &sha);
                        Reply::err(&msg)
                    }
                    Err(DescribeError::Unreachable) => {
                        self.audit(s, &verb, 0, &sha);
                        Reply::err(Self::ERR_PROVIDER_UNREACHABLE)
                    }
                    Err(DescribeError::Timeout) => {
                        self.audit(s, &verb, 0, &sha);
                        Reply::err(Self::ERR_PROVIDER_TIMEOUT)
                    }
                    Err(DescribeError::Cancelled) => {
                        if ct.is_cancelled() {
                            Reply::err_close(Self::ERR_INTERNAL)
                        } else if stop.is_cancelled() {
                            self.audit(s, &verb, 0, &sha);
                            Reply::err(if self.live().ai.enabled {
                                self.lock_error_for(s).unwrap_or(Self::ERR_LOCKED)
                            } else {
                                Self::ERR_AI_OFF
                            })
                        } else {
                            self.audit(s, &verb, 0, &sha);
                            Reply::err(Self::ERR_PROVIDER_TIMEOUT)
                        }
                    }
                }
            }
            _ => Reply::err(Self::USAGE_DESCRIBE),
        }
    }

    pub fn touches_guarded_settings(root: &Value) -> bool {
        let Some(obj) = root.as_object() else {
            return false;
        };
        for (g_name, g_val) in obj {
            if Self::GUARDED_SETTING_GROUPS.contains(&g_name.as_str()) {
                return true;
            }
            if let Some(sub) = g_val.as_object() {
                for k_name in sub.keys() {
                    if Self::GUARDED_SETTING_KEYS
                        .iter()
                        .any(|&(g, k)| g == g_name && k == k_name)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn set_stamp(&self, m: &EpochStamp) {
        let epoch = self.pipe_lock_epoch.load(Ordering::SeqCst);
        *m.lock().unwrap_or_else(|e| e.into_inner()) = (Some(self.monotonic_now()), epoch);
    }

    // PRIVACY: presence, unlock and token ages use the monotonic clock, so setting the PC clock back never makes an old check count as new.
    fn recent(&self, m: &EpochStamp) -> bool {
        let (at, epoch) = *m.lock().unwrap_or_else(|e| e.into_inner());
        epoch == self.pipe_lock_epoch.load(Ordering::SeqCst)
            && at.is_some_and(|at| {
                self.monotonic_now().saturating_duration_since(at) <= Duration::from_secs(60)
            })
    }

    fn fresh_presence(&self) -> bool {
        if br_contracts::developer::active(&self.settings()) {
            return true;
        }
        self.recent(&self.last_unlock) || self.recent(&self.last_presence)
    }

    fn end_all_bypass(&self) {
        self.d.settings.bypass().end_all();
        if let Err(e) = self.d.settings.end_bypass(&BypassFeature::ALL, (self.d.store)().as_deref()) {
            Log::warn_err("bypass: end not saved, tried again", &e);
        }
    }

    fn hello_works(&self) -> bool {
        let keys = &self.d.keys;
        keys.hello_available() || (!keys.hello_checked() && keys.reprobe_hello())
    }

    fn can_check_identity(&self) -> bool {
        self.password_is_set() || self.hello_works()
    }

    // PRIVACY: a real Windows Hello or password check in the last 60 seconds. Developer Mode and a PC without either method do not count.
    fn identity_error(&self, key: &'static str) -> Option<String> {
        if !self.can_check_identity() {
            return Some(Self::ERR_NO_METHOD.to_string());
        }
        (!self.recent(&self.last_identity)).then(|| Self::err_presence_required(&[key]))
    }

    // PRIVACY: a listed reader is never asked about again. ipc.allowClients only limits who may connect.
    fn new_reader_error(&self, old: &Settings, new: &Settings) -> Option<String> {
        let added = new.ipc.read_clients.iter().any(|c| !old.ipc.read_clients.contains(c));
        if added { self.identity_error("ipc.readClients") } else { None }
    }

    fn bypass_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        let rest = rest.trim();
        if rest.is_empty() {
            return self.bypass_reply();
        }
        if rest.starts_with('{') {
            return self.bypass_start(s, rest);
        }
        let (sub, what) = split_verb(rest);
        if sub.eq_ignore_ascii_case("end") && !what.trim().is_empty() {
            if !self.d.settings.bypass().end_program_row(what.trim()) {
                return Reply::err("That approval has ended already.");
            }
            self.audit(s, "bypass off program", 1, "");
            self.d.agent.on_warnings_changed();
            return self.bypass_reply();
        }
        if !sub.eq_ignore_ascii_case("off") {
            return Reply::err(Self::USAGE_BYPASS);
        }
        let features = match what.trim() {
            "" | "all" => {
                self.d.settings.bypass().end_all();
                BypassFeature::ALL.to_vec()
            }
            list => {
                let ids: Vec<String> = list.split(',').map(|i| i.trim().to_string()).collect();
                match parse_bypass_features(&ids) {
                    Some(f) => f,
                    None => return Reply::err(Self::USAGE_BYPASS),
                }
            }
        };
        let saved = self.d.settings.end_bypass(&features, (self.d.store)().as_deref());
        self.audit(s, &format!("bypass off {}", bypass_ids(&features)), 1, "");
        self.d.agent.on_warnings_changed();
        match saved {
            Ok(()) => self.bypass_reply(),
            Err(e) => {
                Log::warn_err("bypass: end not saved, tried again", &e);
                Reply::err(Self::ERR_BYPASS_END_NOT_SAVED)
            }
        }
    }

    fn bypass_reply(&self) -> Reply {
        let state = BypassState {
            active: self.d.settings.bypass().active(),
            programs: self.d.settings.bypass().programs(),
            can_turn_on: self.can_check_identity(),
            minutes: BYPASS_MINUTES.to_vec(),
            long_from_minutes: BYPASS_LONG_FROM_MINUTES,
        };
        Reply::ok(CoreJson::to_string(&state).unwrap())
    }

    // PRIVACY: UI pipe only, unlocked, with a real identity check of the last 60 seconds in the same lock epoch, and a second yes for long times.
    fn bypass_start(&self, s: &ClientSession, json: &str) -> Reply {
        let Ok(req) = serde_json::from_str::<BypassRequest>(json) else {
            return Reply::err(Self::USAGE_BYPASS);
        };
        let Some(features) = parse_bypass_features(&req.features) else {
            return Reply::err(Self::USAGE_BYPASS);
        };
        if !bypass_minutes_ok(req.minutes) {
            return Reply::err("Invalid minutes.");
        }
        if let Some(locked) = self.lock_error(PipeKind::Ui) {
            return Reply::err(locked);
        }
        if bypass_is_long(req.minutes) && !req.long_confirmed {
            return Reply::err(Self::ERR_BYPASS_LONG);
        }
        let settings = &self.d.settings;
        let epoch = settings.bypass().epoch();
        if let Some(err) = self.identity_error(BYPASS_KEY) {
            return Reply::err(&err);
        }
        if !settings.bypass().loaded()
            && let Some(ref home) = self.d.home
        {
            let db = (self.d.store)();
            crate::settings_guard::SettingsGuard::settle_bypass(home, &self.d.keys, settings, db.as_deref());
        }
        let before = self.settings();
        if let Err(e) = settings.turn_bypass_on(&features, req.minutes, epoch, BypassToken::identity_checked()) {
            return Reply::err(&e);
        }
        let how_long = match req.minutes {
            BYPASS_FOREVER => UNTIL_OFF.to_string(),
            m => format!("{m} min"),
        };
        self.audit(s, &format!("bypass on {} {how_long}", bypass_ids(&features)), 1, "");
        self.after_settings_change(s, &before, &self.settings(), &[BYPASS_KEY]);
        self.forget_bypass_ends(&features, epoch);
        self.d.agent.on_warnings_changed();
        self.bypass_reply()
    }

    fn forget_bypass_ends(&self, features: &[BypassFeature], epoch: u64) {
        let (Some(home), Some(db)) = (&self.d.home, (self.d.store)()) else {
            return;
        };
        let signed = crate::settings_guard::bypass_signed(home, &self.d.keys, &self.d.settings, &db, features);
        if !signed || !self.d.settings.forget_bypass_ends(features, &db, epoch) {
            Log::warn("bypass: older ends kept, it may be off after a restart");
        }
    }

    // PRIVACY: confirm-presence is accepted only over the trusted UI pipe and gates weakening privacy settings for 60 seconds.
    fn confirm_presence_verb(
        &self,
        s: &ClientSession,
        rest: &str,
        ct: &CancelToken,
    ) -> Reply {
        if s.kind != PipeKind::Ui {
            return Reply::err("Unknown command 'confirm-presence'.");
        }
        if !rest.is_empty() {
            let Some(pw) = self.d.password.as_deref() else {
                return Reply::err(Self::ERR_NO_PASSWORD);
            };
            match pw.verify(Some(rest)) {
                PasswordCheck::NotSet => return Reply::err(Self::ERR_NO_PASSWORD),
                PasswordCheck::Throttled => {
                    return Reply::err(&Self::err_too_many(pw.retry_after_seconds().max(1)));
                }
                PasswordCheck::Wrong => {
                    self.audit(s, "confirm-presence password", 0, "");
                    let wait = pw.retry_after_seconds();
                    return if wait > 0 {
                        Reply::err(&Self::err_too_many(wait))
                    } else {
                        Reply::err(Self::ERR_WRONG_PASSWORD)
                    };
                }
                PasswordCheck::Ok => {
                    if ct.is_cancelled() {
                        self.audit(s, "confirm-presence password", 0, "");
                        return Reply::err(Self::ERR_UNLOCK_CANCELLED);
                    }
                    self.set_stamp(&self.last_presence);
                    self.set_stamp(&self.last_identity);
                    self.audit(s, "confirm-presence password", 1, "");
                    return Reply::ok("null".to_string());
                }
            }
        }

        if self.d.keys.hello_available() || !self.d.keys.hello_checked() {
            let res = self
                .d
                .agent
                .verify_user_message(Self::PRESENCE_HELLO_MESSAGE, ct);
            // PRIVACY: a check whose dialog was closed in the meantime confirms nothing.
            if ct.is_cancelled() {
                self.audit(s, "confirm-presence hello", 0, "");
                return Reply::err(Self::ERR_UNLOCK_CANCELLED);
            }
            if res.is_verified() {
                self.set_stamp(&self.last_presence);
                self.set_stamp(&self.last_identity);
                self.audit(s, "confirm-presence hello", 1, "");
                return Reply::ok("null".to_string());
            }
            if res.is_unavailable() {
                self.d.keys.set_hello_unavailable();
            } else {
                self.audit(s, "confirm-presence hello", 0, "");
                return Reply::err(hello_result_error(res));
            }
        }

        if self.password_is_set() {
            return Reply::err(Self::ERR_HELLO_MISSING);
        }
        if self.d.agent.is_unlocked() && !self.key_needs_passphrase() {
            self.set_stamp(&self.last_presence);
            Log::info(
                "confirm-presence: no Hello or password on this PC; accepted from unlocked UI pipe",
            );
            self.audit(s, "confirm-presence (no method)", 1, "");
            return Reply::ok("null".to_string());
        }
        Reply::err(Self::ERR_LOCKED)
    }

    fn consent_verb(&self, s: &ClientSession) -> Reply {
        if self.d.settings.load_error().is_some() {
            return Reply::err(SettingsStore::ERR_UNREADABLE);
        }
        if !self.fresh_presence() {
            if self.d.keys.hello_available() || self.password_is_set() {
                return Reply::err(Self::ERR_PRESENCE_REQUIRED);
            }
            Log::info("consent without presence: no Hello or password on this PC");
        }
        self.d.agent.consent();
        let now = self.settings();
        if now.capture.consented {
            self.confirm_guarded(&now, &["capture.consented"]);
        }
        self.audit(s, "settings privacy consent", 1, "");
        if let Some(ref home) = self.d.home
            && let Err(e) = crate::privacy_log::append(home, self.now(), "consent", &[])
        {
            Log::warn_err("privacy.log append failed", &e.to_string());
        }
        Reply::ok("null".to_string())
    }

    fn key_protection_error(&self, root: &Value) -> Option<&'static str> {
        let sec = root.get("security").and_then(Value::as_object)?;
        let protection = sec.get("keyProtection").and_then(Value::as_str);
        let method = sec.get("unlockMethod").and_then(Value::as_str);
        if protection.is_none() && method.is_none() {
            return None;
        }
        let s = self.settings();
        let file_mode = self.d.keys.protection();
        let next_prot = protection.unwrap_or(&s.security.key_protection);
        let next_method = method.unwrap_or(&s.security.unlock_method);
        if next_prot == KeyVault::MODE_PASSPHRASE
            && next_method == "password"
            && file_mode != KeyVault::MODE_PASSPHRASE
        {
            return Some(Self::ERR_PASSPHRASE_FIRST);
        }
        if next_prot == KeyVault::MODE_PASSPHRASE
            && next_method == "hello"
            && self.hello_missing()
            && file_mode != KeyVault::MODE_PASSPHRASE
        {
            return Some(Self::ERR_PASSPHRASE_NEEDS_HELLO);
        }
        if let Some(to) = self.leaves_passphrase(root)
            && !self.passphrase_typed_for(to, false)
        {
            return Some(Self::ERR_PASSPHRASE_NEEDED);
        }
        None
    }

    // PRIVACY: after an unlock with the recovery code the passphrase counts as forgotten, and the presence check confirms the change instead.
    fn leaves_passphrase<'a>(&self, root: &'a Value) -> Option<&'a str> {
        let to = root.get("security")?.get("keyProtection")?.as_str()?;
        let leaves = to != KeyVault::MODE_PASSPHRASE
            && to != self.settings().security.key_protection
            && self.d.keys.protection() == KeyVault::MODE_PASSPHRASE
            && self.d.keys.key_loaded()
            && !self.unlocked_with_recovery.load(Ordering::Acquire);
        leaves.then_some(to)
    }

    fn passphrase_typed_for(&self, to: &str, use_up: bool) -> bool {
        let mut slot = self.leave_passphrase.lock().unwrap_or_else(|e| e.into_inner());
        let ok = slot.as_ref().is_some_and(|g| {
            g.to == to
                && g.epoch == self.pipe_lock_epoch.load(Ordering::SeqCst)
                && self.monotonic_now().saturating_duration_since(g.at) <= Duration::from_secs(60)
        });
        if use_up {
            *slot = None;
        }
        ok
    }

    fn turns_audio_on(current: &br_contracts::Settings, merged: &br_contracts::Settings) -> bool {
        (merged.audio.system && !current.audio.system) || (merged.audio.mic && !current.audio.mic)
    }

    fn performance_verb(&self, args: &[&str]) -> Reply {
        if args.first().copied() != Some("estimate") || args.len() != 1 {
            return Reply::err("Usage: performance estimate");
        }
        let since_ms = (Utc::now() - ChronoDuration::hours(24)).timestamp_millis();
        let recent = (self.d.store)()
            .and_then(|st| st.recent_bytes(since_ms).ok())
            .unwrap_or_default();
        let stored = self.d.settings.current();
        let eff = self.d.settings.effective_of(&stored);
        let mut per_mode = serde_json::Map::new();
        for mode in br_contracts::performance::PerfMode::ALL {
            if let Some(bytes) = br_contracts::performance::estimate_per_day(&recent, &eff, mode) {
                per_mode.insert(
                    mode.as_str().to_string(),
                    Value::Number(serde_json::Number::from(bytes)),
                );
            }
        }
        let hwcheck_weak = self
            .d
            .home
            .as_ref()
            .map(|h| DataPaths::hwcheck_cache(h))
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| {
                serde_json::from_slice::<br_contracts::performance::HwCheckVerdict>(&b).ok()
            })
            .is_some_and(|v| v.weak);
        let bench_duty = self.load_report().and_then(|rep| {
            let inf = rep.inference.as_ref()?;
            let dev = inf
                .devices
                .iter()
                .filter(|d| {
                    d.ok && d.image_ms > 0.0
                        && d.device == inf.chosen
                        && (inf.chosen_adapter.is_none() || d.adapter == inf.chosen_adapter)
                })
                .find(|d| d.model.as_deref() == Some("embeddinggemma-2"))
                .or_else(|| {
                    inf.devices.iter().find(|d| {
                        d.ok && d.image_ms > 0.0
                            && d.device == inf.chosen
                            && (inf.chosen_adapter.is_none() || d.adapter == inf.chosen_adapter)
                    })
                })?;
            let kps = Recommender::expected_keyframes_per_second(
                Recommender::captured_monitors(&rep.hardware, &eff),
                eff.capture.interval_ms,
            );
            Some(Recommender::duty(dev.image_ms, kps))
        });
        let payload = serde_json::json!({
            "perMode": per_mode,
            "hours": recent.hours_covered,
            "captures": recent.captures,
            "hwcheckWeak": hwcheck_weak,
            "benchDuty": bench_duty,
        });
        Reply::ok(CoreJson::to_string(&payload).unwrap())
    }

    fn settings_verb(&self, session: &ClientSession, rest: &str) -> Reply {
        let (sub, json) = split_verb(rest);
        match sub.to_ascii_lowercase().as_str() {
            "get" if json.is_empty() => Reply::ok(CoreJson::to_string(&self.settings()).unwrap()),
            "effective" if json.is_empty() => {
                let stored = self.d.settings.current();
                let ctx = self.d.settings.perf_context();
                let eff = self.d.settings.effective_of(&stored);
                let active = br_contracts::performance::active_mode(&stored.performance, &ctx);
                let mut sources = serde_json::Map::new();
                for (k, _v, src) in br_contracts::performance::sources(&stored, &eff, &ctx) {
                    sources.insert(k, Value::String(src.api_str()));
                }
                let payload = serde_json::json!({
                    "settings": eff,
                    "sources": sources,
                    "activeMode": active.as_str(),
                    "onBattery": ctx.on_battery,
                    "hasBattery": ctx.has_battery,
                });
                Reply::ok(CoreJson::to_string(&payload).unwrap())
            }
            "reset" if json.is_empty() => {
                if self.d.settings.load_error().is_none() {
                    return Reply::err(
                        if self.lock_error(PipeKind::Ui) == Some(Self::ERR_LOCKED) {
                            Self::ERR_LOCKED
                        } else {
                            Self::ERR_NOTHING_TO_RESET
                        },
                    );
                }
                match self.d.settings.reset_unreadable() {
                    Ok(true) => {
                        self.audit(session, "settings reset", 1, "");
                        Reply::ok(CoreJson::to_string(&self.settings()).unwrap())
                    }
                    Ok(false) => Reply::err(Self::ERR_NOTHING_TO_RESET),
                    Err(e) => Reply::err(&e.to_string()),
                }
            }
            "set" if !json.is_empty() => {
                let Ok(root) = serde_json::from_str::<Value>(json) else {
                    return Reply::err(Self::ERR_JSON);
                };
                if let Some(locked) = self.lock_error(PipeKind::Ui)
                    && Self::touches_guarded_settings(&root)
                    && !(self.no_unlock_path() && only_unlock_method(&root))
                {
                    return Reply::err(locked);
                }
                if let Some(sec) = root.get("security")
                    && json_str(sec, "unlockMethod") == Some("password")
                    && !self.d.password.as_ref().is_some_and(|p| p.is_set())
                {
                    return Reply::err(Self::ERR_NO_PASSWORD);
                }
                if let Some(key_err) = self.key_protection_error(&root) {
                    return Reply::err(key_err);
                }
                let (current, merged) = match self.d.settings.preview_update(&root) {
                    Ok(pair) => pair,
                    Err(err) => return Reply::err(&err),
                };
                if Self::turns_audio_on(&current, &merged) && !self.d.agent.audio_models_ready() {
                    return Reply::err(Self::ERR_AUDIO_MODELS);
                }
                let mut weakened = br_contracts::weakened_keys(&current, &merged);
                let proven = weakened.contains(&br_contracts::LOCAL_CHECKED_MODEL) && self.proven_local(&merged);
                if proven {
                    weakened.retain(|&k| k != br_contracts::LOCAL_CHECKED_MODEL);
                }
                let leaves = self.leaves_passphrase(&root);
                let mut ask = weakened.clone();
                ask.retain(|&k| {
                    !(k == br_contracts::KEY_PROTECTION && leaves.is_some())
                        && !(k == br_contracts::UNLOCK_METHOD && self.no_unlock_path())
                });
                if !ask.is_empty() && !self.fresh_presence() {
                    return Reply::err(&Self::err_presence_required(&ask));
                }
                if let Some(err) = self.new_reader_error(&current, &merged) {
                    return Reply::err(&err);
                }
                if let Some(to) = leaves
                    && !self.passphrase_typed_for(to, true)
                {
                    return Reply::err(Self::ERR_PASSPHRASE_NEEDED);
                }
                let old_dev_active = br_contracts::developer::active(&current);
                if let Some(err) = self.d.settings.try_update(&root) {
                    return Reply::err(&err);
                }
                let s = self.settings();
                self.after_settings_change(session, &current, &s, &weakened);
                if proven {
                    self.confirm_guarded(&s, &[br_contracts::LOCAL_CHECKED_MODEL]);
                }
                let new_dev_active = br_contracts::developer::active(&s);
                if new_dev_active != old_dev_active {
                    let event = if new_dev_active {
                        "developer mode on"
                    } else {
                        "developer mode off"
                    };
                    self.audit(session, event, 1, "");
                    if let Some(ref home) = self.d.home
                        && let Err(e) = crate::privacy_log::append(home, self.now(), event, &[])
                    {
                        Log::warn_err("privacy.log append failed", &e.to_string());
                    }
                }
                if !s.privacy.search_history
                    && let Some(st) = (self.d.store)()
                    && let Err(e) = st.delete_history(None)
                {
                    Log::warn_err("history clear failed", &e.to_string());
                }
                if !s.ai.chat_history
                    && !self.is_locked(PipeKind::Ui)
                    && let Some(st) = (self.d.store)()
                    && let Err(e) = st.delete_chats(None)
                {
                    Log::warn_err("chat clear failed", &e.to_string());
                }
                Reply::ok(CoreJson::to_string(&s).unwrap())
            }
            _ => Reply::err(Self::USAGE_SETTINGS),
        }
    }

    fn replay(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let (sub, tail) = split_verb(rest);
        let args: Vec<&str> = tail.split_whitespace().collect();
        let purge_epoch = self.purge_all_epoch.load(Ordering::Acquire);
        let sub_lower = sub.to_ascii_lowercase();
        if s.kind == PipeKind::Public {
            if !args.is_empty() || !matches!(sub_lower.as_str(), "save" | "list") {
                return Reply::err(Self::USAGE_REPLAY_PUBLIC);
            }
            if sub_lower == "save" && self.control_off(s) {
                return Reply::err(Self::ERR_CONTROL_OFF);
            }
        }

        let res: Result<Reply, AgentError> = match sub_lower.as_str() {
            "save" if args.is_empty() => {
                if self.key_needs_passphrase() {
                    return Reply::err(Self::ERR_LOCKED);
                }
                self.d
                    .agent
                    .save_replay(ct)
                    .map(|clip: ReplayClip| Reply::ok(CoreJson::to_string(&clip).unwrap()))
            }
            "list" if args.is_empty() => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                if let Some(no) = self.read_refused(s, "replay list", ct) {
                    return no;
                }
                let items = self.d.agent.list_replays();
                self.audit(s, "replay list", items.len() as i32, "");
                Ok(Reply::ok(
                    CoreJson::to_string(&ItemsReply { items }).unwrap(),
                ))
            }
            "export" if args.len() >= 2 => {
                let (id, path_raw) = split_verb(tail);
                let path = path_raw.trim();
                if !is_abs_path(path) {
                    return Reply::err(Self::USAGE_REPLAY);
                }
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                let lock_tok = self.lock_token(s.kind);
                let linked = CancelSource::linked2(ct, &lock_tok);
                let _export_guard = ActiveExportGuard::acquire(&self.active_exports);
                self.d
                    .agent
                    .export_replay(id, Path::new(path), &linked.token())
                    .map(|()| {
                        if self.is_locked(s.kind) {
                            let _ = fs::remove_file(path);
                            return Reply::err(Self::ERR_LOCKED);
                        }
                        self.audit(s, "replay export", 1, "");
                        Reply::ok("null".to_string())
                    })
            }
            // PRIVACY: a replay is played from pieces in memory, so no unencrypted file is written; the lock is checked for every piece.
            "read" if args.len() == 2 => {
                let Ok(offset) = args[1].parse::<u64>() else {
                    return Reply::err(Self::USAGE_REPLAY);
                };
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                self.d.agent.read_replay(args[0], offset).map(|mut part| {
                    let reply = if self.is_locked(s.kind) {
                        Reply::err(Self::ERR_LOCKED)
                    } else {
                        Reply::ok(CoreJson::to_string(&part).unwrap())
                    };
                    part.bytes.zeroize();
                    if offset == 0 {
                        self.audit(s, "replay play", 1, "");
                    }
                    reply
                })
            }
            "delete" if args.len() == 1 => {
                if let Some(locked) = self.lock_error_for(s) {
                    return Reply::err(locked);
                }
                self.d
                    .agent
                    .delete_replay(args[0])
                    .map(|()| Reply::ok("null".to_string()))
            }
            _ => return Reply::err(Self::USAGE_REPLAY),
        };

        match res {
            Ok(reply) => reply,
            Err(ref e)
                if self.purge_all_epoch.load(Ordering::Acquire) != purge_epoch
                    || is_replay_purge_refusal(e) =>
            {
                Log::info(&format!("replay {sub_lower}: purge all ran during it"));
                Reply::err(Self::ERR_PURGED_DURING)
            }
            Err(AgentError::Cancelled) if !ct.is_cancelled() => Reply::err(Self::ERR_LOCKED),
            Err(AgentError::Cancelled) => Reply::err_close(Self::ERR_INTERNAL),
            Err(AgentError::Locked) => Reply::err(Self::ERR_LOCKED),
            Err(AgentError::InvalidOperation(ref m)) if m == Self::ERR_LOCKED => {
                Reply::err(Self::ERR_LOCKED)
            }
            Err(AgentError::InvalidOperation(ref m)) if m == Self::ERR_REPLAY_OFF => {
                Log::info(&format!("replay {sub_lower}: instant replay is off"));
                Reply::err(Self::ERR_REPLAY_OFF)
            }
            Err(AgentError::InvalidOperation(ref m)) if m == Self::ERR_NOT_IN_LITE => {
                Reply::err(Self::ERR_NOT_IN_LITE)
            }
            Err(AgentError::InvalidOperation(ref m)) if m == Self::ERR_REPLAY_DRIVE_FULL => {
                Log::warn("replay not saved: the drive is full");
                Reply::err(Self::ERR_REPLAY_DRIVE_FULL)
            }
            Err(AgentError::NotFound) => Reply::err(Self::ERR_NOT_FOUND),
            Err(e) => {
                Log::error_err("replay command failed", &e.to_string());
                Reply::err(Self::ERR_INTERNAL)
            }
        }
    }

    fn bench(&self, s: &ClientSession, args: &[&str], rest: &str, ct: &CancelToken) -> Reply {
        if args.is_empty() {
            return match self.d.agent.bench(ct) {
                Ok(r) => Reply::ok(CoreJson::to_string(&r).unwrap()),
                Err(AgentError::Cancelled) if ct.is_cancelled() => {
                    Reply::err_close(Self::ERR_INTERNAL)
                }
                Err(_) => Reply::err(Self::ERR_INTERNAL),
            };
        }
        if args[0].eq_ignore_ascii_case("remember") {
            let (_, json) = split_verb(rest);
            return self.bench_remember(json);
        }
        if args.len() != 1 {
            return Reply::err(Self::USAGE_BENCH);
        }
        match args[0].to_ascii_lowercase().as_str() {
            "undo" => self.bench_undo(s),
            "full" => {
                let sw = Instant::now();
                let mut report = match self.d.agent.bench_full(ct) {
                    Ok(r) => r,
                    Err(AgentError::Cancelled) if ct.is_cancelled() => {
                        return Reply::err_close(Self::ERR_INTERNAL);
                    }
                    Err(_) => return Reply::err(Self::ERR_INTERNAL),
                };
                if let Some(search) = self.run_search_bench(s.kind) {
                    report.search = Some(search);
                }
                report.took_ms = report.took_ms.max(sw.elapsed().as_millis() as i64);
                let eff_s = self.live();
                let rec_limits = crate::recommender::RecLimits {
                    cpu_limit_pct: eff_s.budget.rec_cpu_limit_pct,
                    realtime_share: eff_s.budget.rec_realtime_share,
                };
                report.recommendations =
                    Recommender::recommend_with(&report, &eff_s, rec_limits);
                report.undo = self.load_report().and_then(|r| r.undo);
                self.save_report(&report);
                Reply::ok(CoreJson::to_string(&report).unwrap())
            }
            "last" => match self.load_report() {
                Some(r) => Reply::ok(CoreJson::to_string(&r).unwrap()),
                None => Reply::err(Self::ERR_NOT_FOUND),
            },
            "cancel" => {
                self.d.agent.bench_cancel();
                Reply::ok("null".to_string())
            }
            _ => Reply::err(Self::USAGE_BENCH),
        }
    }

    fn bench_remember(&self, json: &str) -> Reply {
        let Ok(undo) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        if !undo.is_object() {
            return Reply::err(Self::ERR_JSON);
        }
        let Some(mut report) = self.load_report() else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        report.undo = Some(match report.undo.take() {
            Some(prev) => crate::recommender::merge_undo(prev, undo),
            None => undo,
        });
        self.save_report(&report);
        Reply::ok("null".to_string())
    }

    fn bench_undo(&self, s: &ClientSession) -> Reply {
        let Some(mut report) = self.load_report() else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        let Some(undo) = report.undo.clone() else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        let reply = self.settings_verb(s, &format!("set {}", CoreJson::to_string(&undo).unwrap()));
        if reply.is_ok() {
            report.undo = None;
            self.save_report(&report);
            Log::info("bench: applied recommendations undone");
        }
        reply
    }

    pub fn run_search_bench(&self, kind: PipeKind) -> Option<SearchBench> {
        let store = (self.d.store)()?;
        if self.is_locked(kind) {
            return None;
        }
        let rows = store.stats().ok()?.rows;
        if rows == 0 {
            return None;
        }
        let dim = store
            .space()
            .map_or(self.settings().index.dim, |sp| sp.dim)
            .max(1) as usize;
        let mut seed = 2026_1110_u64;
        let mut next_f32 = || -> f32 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let u = ((seed >> 11) as f64) / ((1u64 << 53) as f64);
            (u * 2.0 - 1.0) as f32
        };
        let mut vec_ms = Vec::with_capacity(20);
        let mut hyb_ms = Vec::with_capacity(20);
        for i in 0..20 {
            let mut q = vec![0.0f32; dim];
            for x in &mut q {
                *x = next_f32();
            }
            let t = Instant::now();
            let _ = store.search(
                &SearchRequest {
                    q: "x".to_string(),
                    limit: Some(10),
                    offset: None,
                    from: None,
                    to: None,
                    app: None,
                    kind: None,
                    mode: SearchMode::Vector,
                    site: None,
                },
                &q,
                10,
                Self::UI_MAX_RESPONSE_BYTES,
            );
            vec_ms.push(t.elapsed().as_secs_f64() * 1000.0);

            let t = Instant::now();
            let _ = store.search(
                &SearchRequest {
                    q: Self::BENCH_WORDS[i % Self::BENCH_WORDS.len()].to_string(),
                    limit: Some(10),
                    offset: None,
                    from: None,
                    to: None,
                    app: None,
                    kind: None,
                    mode: SearchMode::Hybrid,
                    site: None,
                },
                &q,
                10,
                Self::UI_MAX_RESPONSE_BYTES,
            );
            hyb_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        Some(SearchBench {
            rows,
            vector_ms: (median(&mut vec_ms) * 100.0).round() / 100.0,
            hybrid_ms: (median(&mut hyb_ms) * 100.0).round() / 100.0,
        })
    }

    fn save_report(&self, report: &BenchReport) {
        let (Some(blobs), Some(home)) = (self.d.blobs.as_ref(), self.d.home.as_ref()) else {
            Log::info("bench report not saved (no key)");
            return;
        };
        if !self.d.keys.key_loaded() {
            Log::info("bench report not saved (no key)");
            return;
        }
        let path = DataPaths::bench_report(home);
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        let Ok(json) = CoreJson::to_string(report) else {
            return;
        };
        let res = (|| -> Result<(), Box<dyn std::error::Error>> {
            let mut w = blobs.open_write(&tmp)?;
            w.write_all(json.as_bytes())?;
            w.finish()?;
            win32::move_replace(&tmp, &path)?;
            Ok(())
        })();
        if let Err(e) = res {
            Log::warn_err("bench report save failed", &e.to_string());
        }
    }

    fn load_report(&self) -> Option<BenchReport> {
        let (Some(blobs), Some(home)) = (self.d.blobs.as_ref(), self.d.home.as_ref()) else {
            return None;
        };
        self.d.keys.key_loaded().then(|| read_bench_report(blobs, home)).flatten()
    }

    fn chat_verb(&self, s: &ClientSession, rest: &str, ct: &CancelToken) -> Reply {
        let Some(ref chat) = self.chat else {
            return Reply::err(Self::ERR_AI_OFF);
        };
        let (sub_raw, tail) = split_verb(rest);
        let sub = sub_raw.to_ascii_lowercase();
        if let Some(locked) = self.lock_error_for(s) {
            return Reply::err(locked);
        }
        match sub.as_str() {
            "list" if tail.is_empty() => {
                let items: Vec<ChatSummary> = chat.list(200);
                Reply::ok(CoreJson::to_string(&ItemsReply { items }).unwrap())
            }
            "get" if !tail.is_empty() => match chat.get(tail.trim()) {
                Some(detail) => {
                    let detail: ChatDetail = detail;
                    Reply::ok(CoreJson::to_string(&detail).unwrap())
                }
                None => Reply::err(Self::ERR_NOT_FOUND),
            },
            "rename" if !tail.is_empty() => {
                let Ok(root) = serde_json::from_str::<Value>(tail) else {
                    return Reply::err(Self::ERR_JSON);
                };
                let (Some(id), Some(title)) = (json_str(&root, "id"), json_str(&root, "title"))
                else {
                    return Reply::err(Self::ERR_JSON);
                };
                if id.is_empty() {
                    return Reply::err(Self::ERR_JSON);
                }
                if chat.rename(id, title) {
                    Reply::ok("null".to_string())
                } else {
                    Reply::err(Self::ERR_NOT_FOUND)
                }
            }
            "bypass" if !tail.is_empty() => self.chat_bypass(s, chat, tail),
            "delete" if !tail.is_empty() => {
                let n = chat.delete(Some(tail.trim()));
                self.audit(s, "chat delete", n, "");
                if n > 0 {
                    Reply::ok("null".to_string())
                } else {
                    Reply::err(Self::ERR_NOT_FOUND)
                }
            }
            "clear" if tail.is_empty() => {
                let n = chat.delete(None);
                self.audit(s, "chat clear", n, "");
                Reply::ok("null".to_string())
            }
            "send" | "approve" | "deny" if !tail.is_empty() => {
                let ai = self.settings().ai;
                if !ai.enabled {
                    return Reply::err(Self::ERR_AI_OFF);
                }
                if !AiDefaults::ask_on(&ai) {
                    return Reply::err(Self::ERR_AI_ASK_OFF);
                }
                if !AiDefaults::key_optional(&ai.provider)
                    && self.d.ai_key.as_ref().and_then(|k| k.read(&ai)).is_none()
                {
                    return Reply::err(Self::ERR_NO_API_KEY);
                }
                let store_for_audit = self.d.store.clone();
                let now_for_audit = self.now.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let pipe_label = s.pipe_label();
                let pid = s.pid;
                let image = s.image.clone();
                let audit: AuditFn = Arc::new(move |verb, n, sha| {
                    if let Some(st) = store_for_audit() {
                        let _ = st.append_audit(&AuditEntry {
                            ts: now_for_audit(),
                            pipe: pipe_label.to_string(),
                            client_pid: pid,
                            client_image: image.clone(),
                            verb: verb.to_string(),
                            result_count: n,
                            query_sha256: sha.to_string(),
                        });
                    }
                });

                let chat_arc = chat.clone();
                let ct_owned = ct.clone();
                if sub == "deny" {
                    let token = tail.trim().to_string();
                    return Reply::stream(move |emit_line| {
                        chat_arc.deny(
                            &token,
                            &mut envelope_emitter::<WireChatEvent, _>(emit_line),
                            &ct_owned,
                            Some(audit),
                        );
                    });
                }

                let Ok(root) = serde_json::from_str::<Value>(tail) else {
                    return Reply::err(Self::ERR_JSON);
                };
                if !root.is_object() {
                    return Reply::err(Self::ERR_JSON);
                }
                if sub == "send" {
                    let chat_id = json_str(&root, "chat")
                        .filter(|c| !c.is_empty())
                        .map(String::from);
                    let text = json_str(&root, "text").unwrap_or("").to_string();
                    return Reply::stream(move |emit_line| {
                        chat_arc.send(
                            chat_id.as_deref(),
                            &text,
                            &mut envelope_emitter::<WireChatEvent, _>(emit_line),
                            &ct_owned,
                            Some(audit),
                        );
                    });
                }

                let Some(tok) = json_str(&root, "token")
                    .filter(|t| !t.is_empty())
                    .map(String::from)
                else {
                    return Reply::err(Self::ERR_JSON);
                };
                let remove: HashSet<String> = root
                    .get("remove")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                Reply::stream(move |emit_line| {
                    chat_arc.approve(
                        &tok,
                        &remove,
                        &mut envelope_emitter::<WireChatEvent, _>(emit_line),
                        &ct_owned,
                        Some(audit),
                    );
                })
            }
            _ => Reply::err(Self::USAGE_CHAT),
        }
    }

    // PRIVACY: as for the other bypass: UI pipe only, unlocked, with an identity check of the last 60 seconds. Turning it off needs none.
    fn chat_bypass(&self, s: &ClientSession, chat: &ChatService, json: &str) -> Reply {
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            return Reply::err(Self::ERR_JSON);
        };
        let id = json_str(&root, "id").filter(|i| !i.is_empty());
        let Some(on) = root.get("on").and_then(Value::as_bool) else {
            return Reply::err(Self::ERR_JSON);
        };
        if s.kind != PipeKind::Ui {
            return Reply::err(Self::USAGE_CHAT);
        }
        if !on {
            let done = id.is_some_and(|id| chat.bypass_off(id));
            self.audit(s, "bypass off chat", i32::from(done), "");
            return if done { Reply::ok(serde_json::json!({ "id": id }).to_string()) } else { Reply::err(Self::ERR_NOT_FOUND) };
        }
        let bypass = self.d.settings.bypass();
        let epoch = bypass.epoch();
        if let Some(err) = self.identity_error(BYPASS_KEY) {
            return Reply::err(&err);
        }
        let Some(id) = chat.bypass_on(id, &BypassToken::identity_checked()) else {
            return Reply::err(Self::ERR_NOT_FOUND);
        };
        if bypass.epoch() != epoch {
            chat.bypass_off(&id);
            return Reply::err("The bypass was ended while it was turned on.");
        }
        self.audit(s, &format!("bypass on chat {UNTIL_OFF}"), 1, "");
        Reply::ok(serde_json::json!({ "id": id }).to_string())
    }

    fn models_verb(&self, args: &[&str], ct: &CancelToken) -> Reply {
        if args.is_empty() {
            return Reply::err(Self::USAGE_MODELS);
        }
        match args[0].to_ascii_lowercase().as_str() {
            "list" if args.len() == 1 => match self.d.agent.models_list() {
                Ok(list) => Reply::ok(CoreJson::to_string(&list).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("models list failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "remove" if args.len() == 2 => match self.d.agent.models_remove(args[1]) {
                Ok(list) => Reply::ok(CoreJson::to_string(&list).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("models remove failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "cancel" if args.len() == 1 => match self.d.agent.models_cancel() {
                Ok(list) => Reply::ok(CoreJson::to_string(&list).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("models cancel failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "download" if args.len() == 2 => {
                let target = args[1].to_string();
                let agent = self.d.agent.clone();
                let ct_owned = ct.clone();
                Reply::stream(move |emit_line| {
                    let res = agent.models_download(
                        &target,
                        &mut envelope_emitter::<ModelsProgress, _>(emit_line),
                        &ct_owned,
                    );
                    match res {
                        Ok(()) => {}
                        Err(AgentError::InvalidOperation(msg)) => {
                            emit_line(Envelope::error(&msg));
                        }
                        Err(AgentError::NotSupported) => {
                            emit_line(Envelope::error("Not supported."));
                        }
                        Err(AgentError::Cancelled) => {
                            if let Ok(line) = Envelope::ok(&ModelsProgress {
                                phase: "cancelled".to_string(),
                                done_bytes: 0,
                                total_bytes: 0,
                                file: None,
                                error: None,
                            }) {
                                emit_line(line);
                            }
                        }
                        Err(e) => {
                            Log::error_err("models download failed", &e.to_string());
                            emit_line(Envelope::error(Self::ERR_INTERNAL));
                        }
                    }
                })
            }
            _ => Reply::err(Self::USAGE_MODELS),
        }
    }

    fn update_verb(&self, args: &[&str], ct: &CancelToken) -> Reply {
        if args.len() != 1 {
            return Reply::err(Self::USAGE_UPDATE);
        }
        match args[0].to_ascii_lowercase().as_str() {
            "status" => match self.d.agent.update_status() {
                Ok(st) => Reply::ok(CoreJson::to_string(&st).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("update status failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "check" => match self.d.agent.update_check(ct) {
                Ok(st) => Reply::ok(CoreJson::to_string(&st).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(AgentError::Cancelled) => Reply::err_close(Self::ERR_INTERNAL),
                Err(e) => {
                    Log::error_err("update check failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            "download" => {
                let agent = self.d.agent.clone();
                let ct_owned = ct.clone();
                Reply::stream(move |emit_line| {
                    let res = agent.update_download(
                        &mut envelope_emitter::<UpdateProgress, _>(emit_line),
                        &ct_owned,
                    );
                    match res {
                        Ok(()) => {}
                        Err(AgentError::InvalidOperation(msg)) => {
                            emit_line(Envelope::error(&msg));
                        }
                        Err(AgentError::NotSupported) => {
                            emit_line(Envelope::error("Not supported."));
                        }
                        Err(AgentError::Cancelled) => {
                            if let Ok(line) = Envelope::ok(&UpdateProgress {
                                phase: "cancelled".to_string(),
                                done_bytes: 0,
                                total_bytes: 0,
                                error: None,
                            }) {
                                emit_line(line);
                            }
                        }
                        Err(e) => {
                            Log::error_err("update download failed", &e.to_string());
                            emit_line(Envelope::error(Self::ERR_INTERNAL));
                        }
                    }
                })
            }
            "apply" => match self.d.agent.update_apply() {
                Ok(st) => Reply::ok(CoreJson::to_string(&st).unwrap()),
                Err(AgentError::InvalidOperation(msg)) => Reply::err(&msg),
                Err(AgentError::NotSupported) => Reply::err("Not supported."),
                Err(e) => {
                    Log::error_err("update apply failed", &e.to_string());
                    Reply::err(Self::ERR_INTERNAL)
                }
            },
            _ => Reply::err(Self::USAGE_UPDATE),
        }
    }

    fn stream_gate(&self, stream: &PipeStream, caller: GateSubCaller, ct: &CancelToken) {
        let cts = Arc::new(CancelSource::linked(ct));
        let sub_ct = cts.token();
        let producer = self.gate_subscribe_stream(caller, cts.clone());
        let drain_handle = cancel_on_close(stream, &cts);
        producer(&mut |line| {
            if stream.write_line(&line, None, &sub_ct).is_err() {
                cts.cancel();
            }
        });
        cts.cancel();
        if let Ok(h) = drain_handle {
            let _ = h.join();
        }
    }

    fn gate_subscribe_stream(
        &self,
        caller: GateSubCaller,
        cts: Arc<CancelSource>,
    ) -> StreamProducer {
        let GateSubCaller { key: caller_key, was_pinned, by_bypass, who } = caller;
        let (tx, rx) = mpsc::sync_channel::<String>(64);
        let sub_ct = cts.token();
        let tx_push = tx.clone();
        let cts_push = cts.clone();
        let push = Arc::new(move |line: String| {
            if tx_push.try_send(line).is_err() && !cts_push.is_cancelled() {
                Log::info("subscriber too slow, disconnected");
                cts_push.cancel();
            }
        });
        let gate_epoch = self.gate_sub_epoch.load(Ordering::Acquire);
        let gate_sub_epoch = self.gate_sub_epoch.clone();
        let d_settings_ev = self.d.settings.clone();
        let d_settings_loop = self.d.settings.clone();
        let key_ev = caller_key.clone();
        let cts_ev = cts.clone();
        // PRIVACY: the gate stream carries only engine event lines (no payloads of private emits, no capture text).
        let event_guard = self.d.agent.on_gate_event(Arc::new(move |line: &str| {
            if !gate_sub_allowed(&d_settings_ev.current(), key_ev.as_deref(), was_pinned) {
                cts_ev.cancel();
                return;
            }
            push(Envelope::ok_raw(line));
        }));
        let key_st = caller_key.clone();
        let cts_st = cts.clone();
        // PRIVACY: blocking or unpinning the caller closes its live gate subscription at once.
        let settings_guard = self.d.settings.on_changed_guarded(move |st| {
            if !gate_sub_allowed(st, key_st.as_deref(), was_pinned) {
                cts_st.cancel();
            }
        });
        Box::new(move |emit| {
            let _guards = (event_guard, settings_guard, tx);
            // PRIVACY: panic, purge, gate off, outside off, or blocking/unpinning the caller drop gate subscriptions before the next line.
            // PRIVACY: a stream that only the bypass let in ends with it.
            let open = || {
                !sub_ct.is_cancelled()
                    && (!by_bypass || d_settings_loop.bypass().covers(who.as_ref(), &AskKind::RecallGate).is_some())
                    && !d_settings_loop.bypass().is_blocked_now(who.as_ref())
                    && gate_sub_epoch.load(Ordering::Acquire) == gate_epoch
                    && gate_sub_allowed(&d_settings_loop.current(), caller_key.as_deref(), was_pinned)
            };
            if open() {
                emit(Envelope::ok_raw(r#"{"subscribed":"gate"}"#));
            }
            while open() {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(line) if open() => emit(line),
                    Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            cts.cancel();
        })
    }

    fn gate_verb(
        &self,
        s: &mut ClientSession,
        rest: &str,
        raw_rest_str: &str,
        ct: &CancelToken,
    ) -> Reply {
        let (sub_raw, sub_rest) = split_verb(rest);
        let sub = sub_raw.to_ascii_lowercase();

        if s.kind == PipeKind::Public {
            // PRIVACY: public pipe allows only gate run/emit/subscribe/status/list/history, when gate.enabled and gate.allowOutsideTrigger are on, for pinned callers.
            if !self.settings().gate.enabled {
                if s.http {
                    self.audit(s, "gate refused off", 0, "");
                }
                return Reply::err("Recall Gate is off.");
            }
            if !self.settings().gate.allow_outside_trigger {
                if s.http {
                    self.audit(s, "gate refused outside off", 0, "");
                }
                return Reply::err("Outside triggers are off.");
            }
            if !matches!(sub.as_str(), "run" | "emit" | "subscribe" | "status" | "list" | "history") {
                if s.http {
                    self.audit(s, "gate refused invalid", 0, "");
                }
                return Reply::err(Self::USAGE_GATE_PUBLIC);
            }
            if self.rate_limited(s) {
                if s.http {
                    self.audit(s, &format!("gate {sub} refused rate"), 0, "");
                }
                return Reply::err(Self::ERR_RATE);
            }
            let verb_label = format!("gate {sub}");
            let (verb_audit, caller_info, by_bypass, who) = match self.check_outside_caller_info(s, &verb_label) {
                Ok(v) => v,
                Err(reply) => return reply,
            };
            let caller = caller_info.display.clone();
            // LOCK: pinned callers get the public projection while locked; runs follow the rule's while_locked in the engine.
            let res = match sub.as_str() {
                "run" => {
                    let Some((rule, payload)) = gate_rule_and_payload(sub_rest) else {
                        if s.http {
                            self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                        }
                        return Reply::err(GATE_RULE_NAME_ERROR);
                    };
                    let payload =
                        match validate_outside_payload(payload) {
                            Ok(p) => p,
                            Err(e) => {
                                if s.http {
                                    self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                                }
                                return Reply::err(e);
                            }
                        };
                    self.d.agent.gate(GateCall::Run {
                        rule,
                        dry: false,
                        source: GateSource::Outside,
                        payload,
                        caller: Some(caller),
                    })
                }
                "emit" => {
                    let (message, _) = split_verb(sub_rest);
                    if !valid_gate_message_name(message) {
                        if s.http {
                            self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                        }
                        return Reply::err("Invalid message name.");
                    }
                    let payload =
                        match validate_outside_payload(raw_rest(raw_rest(raw_rest_str)).trim()) {
                            Ok(p) => p,
                            Err(e) => {
                                if s.http {
                                    self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                                }
                                return Reply::err(e);
                            }
                        };
                    self.d.agent.gate(GateCall::Emit {
                        message: message.to_string(),
                        source: GateSource::Outside,
                        payload,
                    })
                }
                "subscribe" if sub_rest.trim().is_empty() => {
                    let was_pinned = caller_info.key.as_deref().is_some_and(|k| {
                        self.settings().gate.outside_clients.iter().any(|c| c == k)
                    });
                    self.audit(s, &verb_audit, 1, "");
                    self.note_outside_call(s, &verb_audit, "ok");
                    let caller = GateSubCaller { key: caller_info.key, was_pinned, by_bypass, who };
                    if s.http {
                        return Reply {
                            line: Envelope::ok_raw(r#"{"subscribed":"gate"}"#),
                            subscribe: Subscription::None,
                            close: false,
                            stream: Some(self.gate_subscribe_stream(
                                caller,
                                Arc::new(CancelSource::linked(ct)),
                            )),
                        };
                    }
                    s.gate_sub_caller = Some(caller);
                    return Reply {
                        line: Envelope::ok_raw(r#"{"subscribed":"gate"}"#),
                        subscribe: Subscription::Gate,
                        close: false,
                        stream: None,
                    };
                }
                "status" | "list" if sub_rest.trim().is_empty() => self
                    .d
                    .agent
                    .gate(GateCall::OutsideList)
                    .map(|json| public_rule_list(&json, sub == "status")),
                "history" => {
                    let Some(rule) = gate_rule_arg(sub_rest) else {
                        if s.http {
                            self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                        }
                        return Reply::err(GATE_RULE_NAME_ERROR);
                    };
                    self.d
                        .agent
                        .gate(GateCall::OutsideHistory { rule })
                        .map(|json| public_history(&json))
                }
                _ => {
                    if s.http {
                        self.audit(s, &format!("{verb_audit} refused invalid"), 0, "");
                    }
                    return Reply::err(Self::USAGE_GATE_PUBLIC);
                }
            };
            self.audit(s, &verb_audit, if res.is_ok() { 1 } else { 0 }, "");
            self.note_outside_call(s, &verb_audit, if res.is_ok() { "ok" } else { "failed" });
            return map_gate_reply(res);
        }

        if s.kind != PipeKind::Ui {
            return Reply::err("Unknown command 'gate'.");
        }

        match sub.as_str() {
            "callers" if sub_rest.is_empty() => {
                let s = self.settings();
                return Reply::ok(
                    serde_json::json!({
                        "pending": self.gate_callers.pending(),
                        "recent": self.gate_callers.recent(),
                        "pinned": s.gate.outside_clients,
                        "blocked": s.gate.outside_blocked,
                    })
                    .to_string(),
                );
            }
            "caller" => return self.gate_caller_answer(s, sub_rest),
            _ => {}
        }

        let raw_payload = raw_rest(raw_rest_str).trim();
        let call = match sub.as_str() {
            "list" if sub_rest.is_empty() => GateCall::List,
            "get" if sub_rest.is_empty() => GateCall::Get,
            "export" if sub_rest.is_empty() => GateCall::Export,
            "set" => {
                let Some((toml, base)) = gate_set_payload(raw_payload) else {
                    return Reply::err("Invalid TOML string.");
                };
                GateCall::Set {
                    toml,
                    base,
                    presence_ok: self.fresh_presence(),
                }
            }
            "import" => {
                let Ok(toml) = serde_json::from_str::<String>(raw_payload) else {
                    return Reply::err("Invalid TOML string.");
                };
                GateCall::Import {
                    toml,
                    presence_ok: self.fresh_presence(),
                }
            }
            "run" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::Run {
                    rule,
                    dry: false,
                    source: GateSource::Ui,
                    payload: None,
                    caller: None,
                }
            }
            "dry-run" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::Run {
                    rule,
                    dry: true,
                    source: GateSource::Ui,
                    payload: None,
                    caller: None,
                }
            }
            "enable" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::Enable {
                    rule,
                    on: true,
                    presence_ok: self.fresh_presence(),
                }
            }
            "disable" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::Enable {
                    rule,
                    on: false,
                    presence_ok: self.fresh_presence(),
                }
            }
            "run-locked" | "hold-locked" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                // PRIVACY: run-locked weakens the lock like ipc.workWhileLocked, so it needs the same fresh presence.
                if sub == "run-locked"
                    && !self.settings().ipc.work_while_locked
                    && !self.fresh_presence()
                {
                    return Reply::err(Self::ERR_PRESENCE_REQUIRED);
                }
                GateCall::WhileLocked {
                    rule,
                    on: sub == "run-locked",
                }
            }
            "history" => {
                let Some(rule) = gate_rule_arg(sub_rest) else {
                    return Reply::err(GATE_RULE_NAME_ERROR);
                };
                GateCall::History {
                    rule,
                }
            }
            "rejected" if sub_rest.is_empty() => GateCall::Rejected,
            "accept-rejected" => {
                let name = sub_rest.trim();
                if !valid_gate_token(name, 128) {
                    return Reply::err("Invalid file name.");
                }
                GateCall::AcceptRejected {
                    name: name.to_string(),
                    presence_ok: self.fresh_presence(),
                }
            }
            "discard-rejected" => {
                let name = sub_rest.trim();
                if !valid_gate_token(name, 128) {
                    return Reply::err("Invalid file name.");
                }
                GateCall::DiscardRejected {
                    name: name.to_string(),
                }
            }
            "edit-begin" if sub_rest.is_empty() => GateCall::EditBegin,
            "edit-apply" => {
                let nonce = sub_rest.trim();
                if !valid_gate_token(nonce, 64) {
                    return Reply::err("Invalid nonce.");
                }
                GateCall::EditApply {
                    nonce: nonce.to_string(),
                    presence_ok: self.fresh_presence(),
                }
            }
            "edit-cancel" => {
                let nonce = sub_rest.trim();
                if !valid_gate_token(nonce, 64) {
                    return Reply::err("Invalid nonce.");
                }
                GateCall::EditCancel {
                    nonce: nonce.to_string(),
                }
            }
            _ => return Reply::err("Usage: gate list|get|export|set|import|run|dry-run|enable|disable|run-locked|hold-locked|history|rejected|accept-rejected|discard-rejected|edit-begin|edit-apply|edit-cancel"),
        };

        map_gate_reply(self.reviewed_gate(call))
    }

    // PRIVACY: a check of the last 60 seconds replaces Windows Hello only; what a rule may do is always listed once before exactly that change is saved.
    fn reviewed_gate(&self, call: GateCall) -> Result<String, AgentError> {
        let mut plain = call.clone();
        match &mut plain {
            GateCall::Set { presence_ok, .. } | GateCall::Import { presence_ok, .. } | GateCall::Enable { presence_ok, .. } => {
                *presence_ok = false;
            }
            _ => return self.d.agent.gate(call),
        }
        let first = self.d.agent.gate(plain.clone());
        let Err(AgentError::InvalidOperation(asked)) = &first else {
            return first;
        };
        if !asked.starts_with(ERR_GATE_PRESENCE) {
            return first;
        }
        let key = crate::rules_hash(&format!("{plain:?}\n{asked}"));
        let shown = self.gate_reviewed.lock().unwrap_or_else(|e| e.into_inner()).replace(key.clone());
        if plain == call || (asked.contains('\n') && shown.as_ref() != Some(&key)) {
            return first;
        }
        let saved = self.d.agent.gate(call);
        *self.gate_reviewed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        saved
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
