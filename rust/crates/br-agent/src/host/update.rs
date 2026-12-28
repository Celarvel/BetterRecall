// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Signed auto-update against GitHub Releases (R8, stage I5).

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use br_contracts::models::LastUpdate;
use br_contracts::{DataPaths, UpdateOffer, UpdateProgress, UpdateStatus, UrgentUpdate};
use br_core::{AgentError, CancelToken, CommandProcessor, atomic_file};
use br_fetch::{Downloader, FetchError, FetchProgress, ModelPlan, ModelsDirLock, StallPolicy, Staged};
use br_integrity::{
    EMERGENCY_JSON, EmergencyManifest, TrustRoot, UPDATE_JSON, UPDATE_SIG_JSON, UpdateManifest, VerifiedTrust,
    same_line, verify_emergency_manifest, verify_update_manifest,
};
use br_trust::{SigFile, parse_rfc3339_utc, verify_next};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_VIRUS_DELETED, ERROR_VIRUS_INFECTED, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CreateProcessW, DETACHED_PROCESS,
    GetExitCodeProcess, INFINITE, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use crate::host::metered::Metered;
use crate::host::setup_fence::SetupFence;
use crate::host::update_models::{ask_setup, is_pinned_repo, same_folder};
use crate::util::AgentLog;

pub const PROD_FEED_URL: &str =
    "https://api.github.com/repos/Celarvel/BetterRecall/releases?per_page=20";
pub const PROD_ALLOWED_PREFIX: &str = "https://github.com/Celarvel/BetterRecall/releases/";

pub const MAX_FEED_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_EMERGENCY_BYTES: usize = 8 * 1024;
pub const MAX_SIG_BYTES: usize = 64 * 1024;
pub const MAX_TRUST_BYTES: usize = 256 * 1024;
pub const MAX_INSTALLER_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const TRUST_EXPIRY_WARN_DAYS: u64 = 30;
const MAX_TRUST_STEPS_PER_CHECK: u64 = 64;

pub const NO_KEY_REASON: &str =
    "This build cannot verify updates (it was built without the release key).";
pub const EVAL_BUILD_REASON: &str =
    "This is an evaluation build, so updates are off. Install a release to get updates.";
pub const RATE_LIMIT_ERROR: &str = "GitHub refused the request (rate limit). Try again later.";
pub const OFFLINE_ERROR: &str = "No internet connection.";

pub const AUTO_INITIAL_DELAY: Duration = Duration::from_secs(10 * 60);
pub const AUTO_WAKE_INTERVAL: Duration = Duration::from_secs(15 * 60);
pub const URGENT_WAKE_INTERVAL: Duration = Duration::from_secs(30);
pub const AUTO_CHECK_AGE_HOURS: i64 = 4;
pub const AUTO_IDLE_THRESHOLD_MS: i64 = 10 * 60 * 1000;

const MAX_DENIED_IN_A_ROW: u32 = 3;
const MAX_METERED_FAILURES: u32 = 2;
const MAX_METERED_LOADS: u64 = 2;
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(250);
const HASH_BUF_LEN: usize = 1024 * 1024;
const STATE_FILE_NAME: &str = "state.json";

const DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_MIN_RATE: (u64, Duration) = (128 * 1024, Duration::from_secs(30));
const DOWNLOAD_MAX_BODY_TIME: Duration = Duration::from_secs(10 * 60);
const DOWNLOAD_RETRY_DELAYS_SECS: [u64; 8] = [1, 2, 4, 8, 15, 30, 30, 30];
const TEST_DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(3);

pub type ModelPlanner = Arc<dyn Fn(&Path) -> io::Result<Option<ModelPlan>> + Send + Sync>;

type ModelsDirFn = Arc<dyn Fn() -> PathBuf + Send + Sync>;

const MODELS_LOCK_WAIT: Duration = Duration::from_secs(10);
const NOTICE_WAIT_HOURS: i64 = 24;
const MAX_URGENT_FAILURES: u32 = 3;
const MODELS_TIME_SAVE_EVERY: Duration = Duration::from_secs(60);
const SETUP_POLL: Duration = Duration::from_secs(1);
const SETUP_PUT_BACK: i32 = 13;
const KEPT_PROGRAM: &str = "kept-program.json";
const RUNS_STEADILY: Duration = Duration::from_secs(60);

#[derive(Clone)]
#[doc(hidden)]
pub struct ModelTestHooks {
    pub planner: ModelPlanner,
    pub base_url: String,
    pub time_limit: Duration,
}

struct NewModels<'a> {
    metered: bool,
    later: bool,
    by_user: bool,
    tell: &'a dyn Fn(&str, u64, u64) -> bool,
}

pub type InstallerLauncher =
    Arc<dyn Fn(&Path, &[String]) -> io::Result<Option<HANDLE>> + Send + Sync>;

struct ProcessHandle(HANDLE);
// SAFETY: HANDLE is an owned Win32 process handle not bound to a thread and closed once in Drop.
unsafe impl Send for ProcessHandle {}
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: self.0 is an owned non-null process handle closed once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[derive(Clone)]
pub struct UpdateTestConfig {
    pub feed_url: String,
    pub allowed_prefix: String,
    pub trust_root: Option<TrustRoot>,
    pub current_version: Option<String>,
    pub fast_retries: bool,
    pub launcher: Option<InstallerLauncher>,
    pub now_override: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoStepOutcome {
    WaitsForWork,
    Disabled,
    NoUpdate,
    Downloaded,
    Deferred,
    Applied,
    Failed,
}

pub struct AutoStep<'a> {
    pub idle_and_busy: &'a dyn Fn() -> (i64, bool),
    pub on_metered_download: &'a dyn Fn(&str, u64),
    pub on_new_models: &'a dyn Fn(&str, u64, u64) -> bool,
    pub may_cut_in: &'a dyn Fn() -> bool,
    pub tell_urgent: &'a dyn Fn(&str, &str) -> bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UrgentInstall {
    pub version: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedState {
    #[serde(default, with = "br_contracts::utc_timestamp::opt")]
    last_check: Option<DateTime<Utc>>,
    #[serde(default)]
    latest: Option<PersistedLatest>,
    #[serde(default)]
    downloaded: Option<String>,
    #[serde(default)]
    failed_version: Option<String>,
    #[serde(default)]
    failed_count: u32,
    #[serde(default, with = "br_contracts::utc_timestamp::opt")]
    failed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    last_install_handled_utc: Option<String>,
    #[serde(default)]
    metered_notice_version: Option<String>,
    #[serde(default)]
    metered_failed_version: Option<String>,
    #[serde(default)]
    metered_failed_count: u32,
    #[serde(default)]
    models_version: Option<String>,
    #[serde(default)]
    models_bytes: Option<u64>,
    #[serde(default)]
    models_notice_version: Option<String>,
    #[serde(default, with = "br_contracts::utc_timestamp::opt")]
    models_notice_waits_since: Option<DateTime<Utc>>,
    #[serde(default)]
    models_try_version: Option<String>,
    #[serde(default)]
    models_try_ms: u64,
    #[serde(default)]
    urgent_told_version: Option<String>,
    #[serde(default)]
    urgent_install: Option<UrgentInstall>,
    #[serde(default)]
    urgent_failed: Option<UrgentInstall>,
    #[serde(default)]
    urgent_failed_told_version: Option<String>,
    #[serde(default)]
    install_started: Option<InstallStarted>,
    #[serde(default)]
    counted_without_report: Option<String>,
    #[serde(default)]
    result: Option<UpdateResult>,
    #[serde(default)]
    unproven: Option<String>,
    #[serde(default)]
    put_back_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateResult {
    #[serde(flatten)]
    pub info: LastUpdate,
    #[serde(default)]
    pub urgent: bool,
    #[serde(default)]
    pub is_put_back: bool,
    #[serde(default)]
    is_told: bool,
    #[serde(default)]
    is_gate_told: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallStarted {
    version: String,
    #[serde(with = "br_contracts::utc_timestamp")]
    at: DateTime<Utc>,
}

impl PersistedState {
    fn is_started(&self, version: &str) -> bool {
        self.install_started.as_ref().is_some_and(|s| s.version == version)
    }

    fn failures(&self, version: &str) -> u32 {
        if self.failed_version.as_deref() == Some(version) { self.failed_count } else { 0 }
    }

    fn note_urgent_failure(&mut self, version: &str) {
        let marked = self.latest.as_ref().filter(|l| l.version == version).and_then(|l| l.emergency.as_ref());
        let marked = marked.map(|m| UrgentInstall { version: version.to_string(), reason: m.mark.reason.clone() });
        let urgent = self.urgent_install.take_if(|u| u.version == version).or(marked);
        if self.failures(version) >= MAX_URGENT_FAILURES && self.urgent_failed_told_version.as_deref() != Some(version) && urgent.is_some() {
            self.urgent_failed = urgent;
        }
    }

    fn record_failure(&mut self, version: &str, now: DateTime<Utc>) {
        if self.failed_version.as_deref() == Some(version) {
            self.failed_count = self.failed_count.saturating_add(1);
        } else {
            self.failed_version = Some(version.to_string());
            self.failed_count = 1;
        }
        self.failed_at = Some(now);
        self.note_urgent_failure(version);
    }

    fn note_result(&mut self, info: LastUpdate) {
        let urgent = self.urgent_install.as_ref().is_some_and(|u| u.version == info.version)
            || self.latest.as_ref().is_some_and(|l| l.version == info.version && l.emergency.is_some());
        let same = self.result.take().filter(|r| (&r.info.version, &r.info.running, r.info.successful) == (&info.version, &info.running, info.successful));
        self.result = Some(UpdateResult {
            urgent: urgent || same.as_ref().is_some_and(|r| r.urgent),
            is_put_back: false,
            is_told: same.as_ref().is_some_and(|r| r.is_told),
            is_gate_told: same.as_ref().is_some_and(|r| r.is_gate_told),
            info,
        });
    }

    fn note_not_installed(&mut self, version: &str, running: &str, reason: &str, at: DateTime<Utc>) {
        self.note_result(LastUpdate {
            version: version.to_string(),
            running: running.to_string(),
            successful: false,
            recording: false,
            at,
            reason: Some(reason.to_string()),
        });
    }

    fn note_put_back(&mut self, version: &str, running: &str, at: DateTime<Utc>) {
        self.result = None;
        self.note_not_installed(version, running, &format!("BetterRecall {version} did not start, so {running} was put back."), at);
        if let Some(r) = self.result.as_mut() {
            r.is_put_back = true;
        }
        self.record_failure(version, at);
        self.put_back_version = Some(version.to_string());
        self.install_started = None;
        self.counted_without_report = None;
    }

    fn is_put_back(&self, version: &str) -> bool {
        self.put_back_version.as_deref().is_some_and(|v| same_version(v, version))
    }

    fn record_metered_failure(&mut self, version: &str) {
        if self.metered_failed_version.as_deref() != Some(version) {
            self.metered_failed_version = Some(version.to_string());
            self.metered_failed_count = 0;
        }
        self.metered_failed_count = self.metered_failed_count.saturating_add(1);
    }

    fn metered_failures(&self, version: Option<&str>) -> u32 {
        if version.is_some() && self.metered_failed_version.as_deref() == version {
            self.metered_failed_count
        } else {
            0
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LastInstallReport {
    version: String,
    exit_code: i32,
    utc: String,
}

fn read_install_report(home: &Path) -> Option<LastInstallReport> {
    serde_json::from_str(&fs::read_to_string(DataPaths::updates_dir(home).join("last-install.json")).ok()?).ok()
}

fn same_version(a: &str, b: &str) -> bool {
    a == b || matches!((Version::parse(a), Version::parse(b)), (Ok(x), Ok(y)) if x == y)
}

fn setup_args(by_user: bool) -> Vec<String> {
    let args: &[&str] = if by_user { &["/S"] } else { &["/S", "/AUTO"] };
    args.iter().map(|a| a.to_string()).collect()
}

fn unchanged_text(version: &str, running: &str) -> String {
    format!("Update {version} did not change the installed version ({running}).")
}

fn take_install_report(persisted: &mut PersistedState, home: &Path, running_version: &str) -> Option<String> {
    let report = read_install_report(home)?;
    if persisted.last_install_handled_utc.as_deref() == Some(&report.utc) {
        return None;
    }
    persisted.last_install_handled_utc = Some(report.utc.clone());
    let version = report.version.as_str();
    let versions = (Version::parse(version), Version::parse(running_version));
    let is_running = version == running_version || matches!(&versions, (Ok(a), Ok(b)) if a == b);
    if report.exit_code == SETUP_PUT_BACK && matches!(&versions, (Ok(a), Ok(b)) if a > b) {
        AgentLog::warn(&format!(
            "update {version} did not start and Setup put version {running_version} back; it is not installed again by itself"
        ));
        let at = DateTime::parse_from_rfc3339(&report.utc).map_or_else(|_| Utc::now(), |t| t.with_timezone(&Utc));
        persisted.note_put_back(version, running_version, at);
        let _ = save_state(&updates_state_path(home), persisted);
        return Some(format!("Update could not be installed (setup exit code {}).", report.exit_code));
    }
    let error = if report.exit_code == 0 && matches!(&versions, (Ok(a), Ok(b)) if a > b) {
        AgentLog::warn(&format!(
            "update {version} reported installed, but version {running_version} is running; not applying it again"
        ));
        Some(unchanged_text(version, running_version))
    } else if report.exit_code != 0 && is_running {
        AgentLog::warn(&format!(
            "update post-swap step failed for {version} (setup exit code {}); running version already updated",
            report.exit_code
        ));
        None
    } else if report.exit_code != 0 && (persisted.downloaded.as_deref() == Some(version) || persisted.is_started(version)) {
        Some(format!("Update could not be installed (setup exit code {}).", report.exit_code))
    } else {
        None
    };
    if let Some(reason) = &error {
        let at = DateTime::parse_from_rfc3339(&report.utc).map_or_else(|_| Utc::now(), |t| t.with_timezone(&Utc));
        persisted.note_not_installed(version, running_version, reason, at);
        if persisted.counted_without_report.take_if(|v| v == version).is_none() {
            persisted.record_failure(version, at);
        }
        if persisted.is_started(version) {
            persisted.install_started = None;
        }
    }
    let _ = save_state(&updates_state_path(home), persisted);
    error
}

fn failure_backoff(failed_count: u32) -> ChronoDuration {
    if failed_count == 0 {
        return ChronoDuration::zero();
    }
    let shift = (failed_count - 1).min(30);
    let hours = (1i64 << shift).min(24);
    ChronoDuration::hours(hours)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedLatest {
    version: String,
    #[serde(default)]
    notes_url: Option<String>,
    #[serde(default, with = "br_contracts::utc_timestamp::opt")]
    published_at: Option<DateTime<Utc>>,
    #[serde(default)]
    installer_bytes: Option<u64>,
    #[serde(default)]
    signed_by: Option<String>,
    // PRIVACY: never read from the state file, which nobody signs; after a start the next check brings it back.
    #[serde(skip)]
    emergency: Option<SignedMark>,
}

#[derive(Debug, Clone)]
struct SignedMark {
    mark: EmergencyManifest,
    bytes: Vec<u8>,
    sig: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    browser_download_url: String,
}

struct VerifiedRelease {
    version: Version,
    notes_url: Option<String>,
    published_at: Option<DateTime<Utc>>,
    manifest: UpdateManifest,
    manifest_bytes: Vec<u8>,
    sig_bytes: Vec<u8>,
    installer_url: String,
    signed_by: String,
    emergency: Option<SignedMark>,
}

impl VerifiedRelease {
    fn latest(&self) -> PersistedLatest {
        PersistedLatest {
            version: self.version.to_string(),
            notes_url: self.notes_url.clone(),
            published_at: self.published_at,
            installer_bytes: Some(self.manifest.size),
            signed_by: (!self.signed_by.is_empty()).then(|| self.signed_by.clone()),
            emergency: self.emergency.clone(),
        }
    }
}

enum CheckOutcome {
    NoRelease,
    Unverifiable {
        version: Version,
        notes_url: Option<String>,
        published_at: Option<DateTime<Utc>>,
    },
    Verified(Box<VerifiedRelease>),
    Rejected(String),
    Offline,
    Cancelled,
}

struct EffectiveConfig {
    feed_url: String,
    allowed_prefix: String,
    trust_root: Option<TrustRoot>,
    current_version: String,
    fast_retries: bool,
    launcher: Option<InstallerLauncher>,
    now_override: Option<DateTime<Utc>>,
}

impl EffectiveConfig {
    fn is_eval(&self) -> bool {
        self.trust_root.as_ref().is_some_and(TrustRoot::is_eval)
    }

    fn install_refusal(&self) -> Option<&'static str> {
        if self.trust_root.is_none() {
            Some(NO_KEY_REASON)
        } else {
            self.is_eval().then_some(EVAL_BUILD_REASON)
        }
    }
}

#[derive(Default)]
struct RuntimeState {
    state: String,
    error: Option<String>,
    install_error: bool,
    denied_in_a_row: u32,
    metered_download: bool,
    is_checked: bool,
    is_watched: bool,
    launched: Option<Instant>,
    persisted: PersistedState,
}

impl RuntimeState {
    fn settle(&mut self, state: &str, error: Option<String>) {
        self.state = state.to_string();
        self.error = error;
        self.install_error = false;
    }
}

pub struct UpdateManager {
    home: PathBuf,
    install_dir: Option<PathBuf>,
    test_config: Mutex<Option<UpdateTestConfig>>,
    runtime: Arc<Mutex<RuntimeState>>,
    update_downloading: Arc<AtomicBool>,
    models_downloading: Arc<AtomicBool>,
    installed_key_revoked: Arc<AtomicBool>,
    metered: Metered,
    models_dir: Option<ModelsDirFn>,
    model_hooks: Mutex<Option<ModelTestHooks>>,
    fence: Arc<SetupFence>,
    is_own_update: bool,
    created: Instant,
    is_steady: AtomicBool,
}

impl UpdateManager {
    pub fn new(
        home: PathBuf,
        update_downloading: Arc<AtomicBool>,
        models_downloading: Arc<AtomicBool>,
    ) -> Self {
        Self::new_with_version(
            home,
            update_downloading,
            models_downloading,
            env!("CARGO_PKG_VERSION"),
        )
    }

    #[doc(hidden)]
    pub fn new_with_version(
        home: PathBuf,
        update_downloading: Arc<AtomicBool>,
        models_downloading: Arc<AtomicBool>,
        running_version: &str,
    ) -> Self {
        let mut persisted = load_state(&updates_state_path(&home));
        let is_running = |v: &str| same_version(v, running_version);
        let is_own_update = match &persisted.install_started {
            Some(s) => is_running(&s.version),
            None => persisted.downloaded.as_deref().is_some_and(is_running),
        };
        let initial_error = take_install_report(&mut persisted, &home, running_version);
        let initial_install_error = initial_error.is_some();
        let initial_state = if initial_install_error {
            "error"
        } else if persisted.downloaded.is_some() {
            "ready"
        } else {
            "idle"
        };

        Self {
            fence: SetupFence::new(&home),
            is_own_update,
            created: Instant::now(),
            is_steady: AtomicBool::new(false),
            home,
            install_dir: None,
            test_config: Mutex::new(None),
            runtime: Arc::new(Mutex::new(RuntimeState {
                state: initial_state.to_string(),
                error: initial_error,
                install_error: initial_install_error,
                denied_in_a_row: 0,
                metered_download: false,
                is_checked: false,
                is_watched: false,
                launched: None,
                persisted,
            })),
            update_downloading,
            models_downloading,
            installed_key_revoked: Arc::new(AtomicBool::new(br_integrity::startup_key_revoked())),
            metered: Metered::default(),
            models_dir: None,
            model_hooks: Mutex::new(None),
        }
    }

    pub fn metered(&self) -> &Metered {
        &self.metered
    }

    fn with_metered_wait(&self, mut st: UpdateStatus) -> UpdateStatus {
        st.waits_for_unmetered = st.auto
            && st.available
            && st.can_install
            && st.downloaded_version != st.latest_version
            && !matches!(st.state.as_str(), "downloading" | "applying")
            && self.waits_when_metered(st.latest_version.as_deref())
            && self.metered.is_metered();
        st.metered_download = st.metered_download && st.state == "downloading" && self.metered.is_metered();
        st
    }

    fn waits_when_metered(&self, version: Option<&str>) -> bool {
        !(self.installed_key_revoked() || self.cuts_in().is_some())
            || self
                .runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .persisted
                .metered_failures(version)
                >= MAX_METERED_FAILURES
    }

    pub fn with_install_dir(mut self, dir: PathBuf) -> Self {
        self.install_dir = Some(dir);
        self
    }

    pub fn with_models_dir(mut self, dir: ModelsDirFn) -> Self {
        self.models_dir = Some(dir);
        self
    }

    #[doc(hidden)]
    pub fn set_model_hooks_for_test(&self, hooks: Option<ModelTestHooks>) {
        *self.model_hooks.lock().unwrap_or_else(|e| e.into_inner()) = hooks;
    }

    fn models_dir(&self) -> PathBuf {
        self.models_dir
            .as_ref()
            .map_or_else(|| DataPaths::models_dir(&self.home, &br_contracts::Settings::default()), |f| f())
    }

    pub fn running_version(&self) -> String {
        self.effective_config().current_version
    }

    pub fn is_own_update(&self) -> bool {
        self.is_own_update
    }

    pub fn waits_for_proof(&self) -> bool {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).persisted.unproven.is_some()
    }

    pub fn note_works(&self, recording: bool, now: DateTime<Utc>) {
        self.note_proof(now, recording, None);
    }

    pub fn note_not_recording(&self, reason: &str, now: DateTime<Utc>) {
        self.note_proof(now, false, Some(reason));
    }

    fn note_proof(&self, now: DateTime<Utc>, recording: bool, problem: Option<&str>) {
        let running = self.effective_config().current_version;
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let Some(version) = rt.persisted.unproven.clone() else {
            return;
        };
        if problem.is_none() {
            rt.persisted.unproven = None;
        }
        AgentLog::info(&match problem {
            None => format!("update {version}: works (recording: {recording})"),
            Some(p) => format!("update {version}: installed, but it saves no new screens: {p}"),
        });
        rt.persisted.note_result(LastUpdate {
            version,
            running,
            successful: problem.is_none(),
            recording,
            at: now,
            reason: problem.map(str::to_string),
        });
        let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
    }

    pub fn result_to_tell(&self) -> Option<UpdateResult> {
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.persisted.result.clone().filter(|r| !r.is_told)
    }

    pub fn result_for_gate(&self) -> Option<UpdateResult> {
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.persisted.result.clone().filter(|r| !r.is_gate_told)
    }

    pub fn note_result_told(&self) {
        self.mark_result(|r| r.is_told = true);
    }

    pub fn note_result_gate_told(&self) {
        self.mark_result(|r| r.is_gate_told = true);
    }

    fn mark_result(&self, mark: impl Fn(&mut UpdateResult)) {
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = rt.persisted.result.as_mut() {
            mark(r);
            let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
        }
    }

    fn urgent(&self) -> Option<EmergencyManifest> {
        let cfg = self.effective_config();
        let running = Version::parse(&cfg.current_version).ok()?;
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.persisted.latest.as_ref()?.emergency.as_ref().map(|e| e.mark.clone()).filter(|e| e.applies_to(&running))
    }

    fn cuts_in(&self) -> Option<EmergencyManifest> {
        let urgent = self.urgent()?;
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        (!rt.persisted.is_put_back(&urgent.version) && rt.persisted.failures(&urgent.version) < MAX_URGENT_FAILURES).then_some(urgent)
    }

    #[doc(hidden)]
    pub fn settle_install(&self, now: DateTime<Utc>) {
        self.note_steady(RUNS_STEADILY);
        let started = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt.persisted.install_started.clone().filter(|_| !rt.is_watched)
        };
        let Some(started) = started else {
            return;
        };
        let running = self.effective_config().current_version;
        let is_older = match (Version::parse(&started.version), Version::parse(&running)) {
            (Ok(new), Ok(old)) => new > old,
            _ => false,
        };
        let is_running = is_older && self.fence.is_setup_closing();
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if rt.is_watched || !rt.persisted.is_started(&started.version) {
            return;
        }
        if is_running {
            rt.settle("applying", None);
            return;
        }
        let error = take_install_report(&mut rt.persisted, &self.home, &running).or_else(|| {
            is_older.then(|| {
                AgentLog::warn(&format!(
                    "update {}: Setup started {} and ended without a result; version {running} is still running",
                    started.version,
                    started.at.to_rfc3339()
                ));
                let reason = "Setup ended before the update was installed.".to_string();
                rt.persisted.note_not_installed(&started.version, &running, &reason, now);
                rt.persisted.record_failure(&started.version, now);
                rt.persisted.counted_without_report = Some(started.version.clone());
                reason
            })
        });
        rt.persisted.install_started = None;
        if same_version(&started.version, &running) {
            rt.persisted.unproven = Some(running.clone());
        }
        if let Some(e) = error {
            rt.settle("error", Some(e));
            rt.install_error = true;
        } else if rt.state == "applying" {
            let has_files = is_older && rt.persisted.downloaded.is_some();
            rt.settle(if has_files { "ready" } else { "idle" }, None);
        }
        let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
    }

    // LOCK: Setup keeps the old program folder while this file exists and may have been killed before its check ended. A version that runs this long is no longer replaced by the old one; the next Setup removes the folder.
    #[doc(hidden)]
    pub fn note_steady(&self, after: Duration) {
        if self.is_steady.load(Ordering::Acquire) || self.created.elapsed() < after || self.fence.is_setup_closing() {
            return;
        }
        self.is_steady.store(true, Ordering::Release);
        if fs::remove_file(DataPaths::updates_dir(&self.home).join(KEPT_PROGRAM)).is_ok() {
            AgentLog::info("update: Setup did not finish its check; this version runs, so it stays");
        }
    }

    fn take_late_report(&self) {
        let running = self.effective_config().current_version;
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if rt.is_watched || rt.persisted.counted_without_report.is_none() {
            return;
        }
        if let Some(e) = take_install_report(&mut rt.persisted, &self.home, &running) {
            rt.settle("error", Some(e));
            rt.install_error = true;
        }
    }

    pub fn urgent_failure_to_tell(&self) -> Option<UrgentInstall> {
        let running = Version::parse(&self.effective_config().current_version).ok()?;
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.persisted.urgent_failed.clone().filter(|u| Version::parse(&u.version).is_ok_and(|v| v > running))
    }

    pub fn note_urgent_failure_told(&self) {
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.persisted.urgent_failed_told_version = rt.persisted.urgent_failed.take().map(|u| u.version);
        let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
    }

    pub fn offer(&self, auto_enabled: bool) -> Option<UpdateOffer> {
        let cfg = self.effective_config();
        if cfg.install_refusal().is_some() {
            return None;
        }
        let latest = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt.persisted.latest.as_ref()?.version.clone()
        };
        let is_newer = match (Version::parse(&latest), Version::parse(&cfg.current_version)) {
            (Ok(v), Ok(running)) => v > running,
            _ => false,
        };
        let is_put_back = self.runtime.lock().unwrap_or_else(|e| e.into_inner()).persisted.is_put_back(&latest);
        let urgent = self.urgent().filter(|_| auto_enabled && !is_put_back).map(|e| UrgentUpdate {
            class: e.class,
            reason: e.reason,
            error: {
                let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                rt.error.clone().filter(|_| rt.state == "error")
            },
        });
        is_newer.then_some(UpdateOffer { version: latest, urgent, put_back: is_put_back })
    }

    pub fn urgent_install_to_tell(&self) -> Option<UrgentInstall> {
        let running = Version::parse(&self.effective_config().current_version).ok()?;
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.persisted.urgent_install.clone().filter(|u| Version::parse(&u.version).is_ok_and(|v| v == running))
    }

    pub fn note_urgent_install(&self, install: Option<UrgentInstall>) {
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.persisted.urgent_install = install;
        let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
    }

    fn tell_urgent_once(&self, urgent: &EmergencyManifest, tell: &dyn Fn(&str, &str) -> bool) {
        let is_told = |rt: &RuntimeState| rt.persisted.urgent_told_version.as_deref() == Some(urgent.version.as_str());
        if is_told(&self.runtime.lock().unwrap_or_else(|e| e.into_inner())) {
            return;
        }
        AgentLog::info(&format!("auto-update: {} is urgent ({}), it installs now", urgent.version, urgent.class));
        if !tell(&urgent.version, &urgent.reason) {
            AgentLog::info("auto-update: the notification about it could not be shown yet");
            return;
        }
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.persisted.urgent_told_version = Some(urgent.version.clone());
        let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
    }

    pub fn is_loading(&self) -> bool {
        self.update_downloading.load(Ordering::Acquire) || self.is_applying()
    }

    pub fn is_offered(&self, version: &str) -> bool {
        let newer = match (Version::parse(version), Version::parse(&self.effective_config().current_version)) {
            (Ok(v), Ok(running)) => v > running,
            _ => false,
        };
        newer && DataPaths::updates_dir(&self.home).join(version).is_dir()
    }

    fn ask_for_models(
        &self,
        cfg: &EffectiveConfig,
        installer: &Path,
        rel: &UpdateManifest,
        ct: &CancelToken,
    ) -> Result<Option<ModelPlan>, String> {
        let hooks = self.model_hooks.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let is_test = self.test_config.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if hooks.is_none() && (is_test || cfg.launcher.is_some()) {
            return Ok(None);
        }
        let mut held = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(installer)
            .map_err(|e| e.to_string())?;
        if !ct_eq_str(&hash_open_file(&mut held).map_err(|e| e.to_string())?, &rel.sha256) {
            return Err("the downloaded installer changed".to_string());
        }
        let work_dir = installer.parent().unwrap_or(&self.home);
        let plan = match &hooks {
            Some(h) => (h.planner)(installer),
            None => ask_setup(installer, work_dir, ct),
        }
        .map_err(|e| e.to_string())?;
        drop(held);
        let Some(plan) = plan.filter(|p| !p.is_empty()) else {
            return Ok(None);
        };
        plan.validate().map_err(|e| e.to_string())?;
        if hooks.is_none() && !is_pinned_repo(&plan.repo) {
            return Err(format!("the model plan names another model repository ({})", plan.repo));
        }
        if plan.version != rel.version {
            return Err(format!("the model plan is for version {}", plan.version));
        }
        if !plan.models_dir.as_deref().is_some_and(|d| same_folder(d, &self.models_dir())) {
            return Err("Setup and BetterRecall use different models folders".to_string());
        }
        Ok(Some(plan))
    }

    fn drop_staged_models(&self) {
        let dir = self.models_dir();
        if fs::symlink_metadata(dir.join(br_fetch::STAGED_DIR)).is_err() {
            return;
        }
        let dropped = ModelsDirLock::acquire(&dir, Some(MODELS_LOCK_WAIT), &|| false)
            .and_then(|lock| br_fetch::discard_staged(&dir, &lock));
        if let Err(e) = dropped {
            AgentLog::warn(&format!("update: the new models were not removed: {e}"));
        }
    }

    fn is_model_notice_held(&self, version: &str, now: DateTime<Utc>, tell: &dyn Fn(&str, u64, u64) -> bool) -> bool {
        let (app, models) = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let p = &rt.persisted;
            let app = p.latest.as_ref().filter(|l| l.version == version).and_then(|l| l.installer_bytes);
            match (p.models_notice_waits_since, app, p.models_bytes) {
                (Some(_), Some(app), Some(models)) if p.models_version.as_deref() == Some(version) => (app, models),
                _ => return false,
            }
        };
        let new = NewModels { metered: false, later: false, by_user: false, tell };
        !self.told_about_models(version, app, models, now, &new)
    }

    fn told_about_models(&self, version: &str, app: u64, models: u64, now: DateTime<Utc>, new: &NewModels<'_>) -> bool {
        let waits_since = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if new.by_user || rt.persisted.models_notice_version.as_deref() == Some(version) {
                return true;
            }
            rt.persisted.models_notice_waits_since
        };
        let told = (new.tell)(version, app, models);
        let waited = waits_since.is_some_and(|t| now.signed_duration_since(t) >= ChronoDuration::hours(NOTICE_WAIT_HOURS));
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if told {
            rt.persisted.models_notice_version = Some(version.to_string());
        }
        rt.persisted.models_notice_waits_since = (!told).then(|| waits_since.unwrap_or(now));
        let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
        told || waited
    }

    fn time_left_for_models(&self, version: &str, limit: Duration, spent: Duration) -> Duration {
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let p = &mut rt.persisted;
        if p.models_try_version.as_deref() != Some(version) {
            p.models_try_version = Some(version.to_string());
            p.models_try_ms = 0;
        }
        p.models_try_ms = p.models_try_ms.saturating_add(u64::try_from(spent.as_millis()).unwrap_or(u64::MAX));
        let left = limit.saturating_sub(Duration::from_millis(p.models_try_ms));
        let _ = save_state(&updates_state_path(&self.home), p);
        left
    }

    fn load_new_models(
        &self,
        installer: &Path,
        rel: &UpdateManifest,
        now: DateTime<Utc>,
        new: &NewModels<'_>,
        sink: &UpdateProgressSink<'_>,
        ct: &CancelToken,
    ) -> bool {
        let cfg = self.effective_config();
        // LOCK: a connection that became metered stops only the models. The installer is complete, and the new version loads the rest.
        let go_on = || {
            let metered = !new.by_user && self.metered.is_metered();
            if metered {
                AgentLog::info("update: the rest of the new models waits for an unmetered connection");
            }
            metered
        };
        let plan = match self.ask_for_models(&cfg, installer, rel, ct) {
            Ok(p) => p,
            Err(_) if ct.is_cancelled() => return go_on(),
            Err(e) => {
                AgentLog::warn(&format!("update: the new version's models were not asked for: {e}"));
                None
            }
        };
        {
            let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt.persisted.models_version = plan.as_ref().map(|p| p.version.clone());
            rt.persisted.models_bytes = plan.as_ref().map(ModelPlan::bytes);
            let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
        }
        let Some(plan) = plan else {
            self.drop_staged_models();
            return true;
        };
        let models_dir = self.models_dir();
        let wait = Some(MODELS_LOCK_WAIT);
        let lock = match ModelsDirLock::acquire(&models_dir, wait, &|| ct.is_cancelled()) {
            Ok(l) => l,
            Err(e) => {
                AgentLog::warn(&format!("update: the new models are not loaded ahead: {e}"));
                return !ct.is_cancelled() || go_on();
            }
        };
        let revoked = self.installed_key_revoked();
        if revoked || new.later || new.metered || self.metered.is_metered() {
            AgentLog::info(if revoked {
                "update: it replaces a withdrawn signing key, so the new models are loaded after it"
            } else if new.later {
                "update: it is urgent, so the new models are loaded after it"
            } else {
                "update: the new models wait for an unmetered connection"
            });
            if let Err(e) = br_fetch::stage_later(&models_dir, &plan, &lock) {
                AgentLog::warn(&format!("update: the new models are not planned: {e}"));
            }
            return true;
        }
        if !self.told_about_models(&plan.version, rel.size, plan.bytes(), now, new) {
            AgentLog::info("update: the new models wait until the notification can be shown");
            return false;
        }
        AgentLog::info(&format!(
            "update: loading {} new models ({} bytes) for {}",
            plan.components.len(),
            plan.bytes(),
            plan.version
        ));
        let mut opts = plan.install_options();
        opts = opts.with_downloader(make_installer_downloader(cfg.fast_retries));
        let mut limit = br_fetch::STAGE_TIME_LIMIT;
        if let Some(h) = self.model_hooks.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            opts.base_url.clone_from(&h.base_url);
            limit = h.time_limit;
        }
        let limit = self.time_left_for_models(&plan.version, limit, Duration::ZERO);
        sink.start_models(plan.bytes());
        let started = Instant::now();
        let saved = Cell::new(Duration::ZERO);
        let save_time = |min: Duration| {
            let new = started.elapsed().saturating_sub(saved.get());
            if new >= min {
                self.time_left_for_models(&plan.version, limit, new);
                saved.set(saved.get() + new);
            }
        };
        let save_every = MODELS_TIME_SAVE_EVERY.min(limit / 10);
        let res = br_fetch::stage_within(limit, &models_dir, &plan, &opts, &lock, sink, &|| {
            save_time(save_every);
            ct.is_cancelled()
        });
        save_time(Duration::ZERO);
        let drop_them = match &res {
            Ok(Staged::Ready) => {
                AgentLog::info("update: the new models are ready");
                false
            }
            Ok(Staged::TimeUp) => {
                AgentLog::info("update: the new models load too slowly; the new version loads the rest");
                false
            }
            Err(FetchError::Cancelled) => false,
            Err(e) => !e.may_pass(),
        };
        if let Err(e) = &res
            && !matches!(e, FetchError::Cancelled)
        {
            AgentLog::warn(&format!("update: the new models were not loaded, the old ones stay: {e}"));
        }
        if drop_them && let Err(e) = br_fetch::discard_staged(&models_dir, &lock) {
            AgentLog::warn(&format!("update: the new models were not removed: {e}"));
        }
        !matches!(res, Err(FetchError::Cancelled)) || go_on()
    }

    pub fn installed_key_revoked(&self) -> bool {
        self.installed_key_revoked.load(Ordering::Acquire)
    }

    pub fn set_test_config(&self, cfg: Option<UpdateTestConfig>) {
        *self.test_config.lock().unwrap_or_else(|e| e.into_inner()) = cfg;
    }

    pub fn can_install(&self) -> bool {
        self.effective_config().install_refusal().is_none()
    }

    pub fn cleanup_on_start(&self) {
        let cfg = self.effective_config();
        self.settle_install(cfg.now_override.unwrap_or_else(Utc::now));
        {
            let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let is_running = |v: &String| same_version(v, &cfg.current_version);
            let before = rt.persisted.unproven.clone();
            rt.persisted.unproven.take_if(|v| !is_running(v));
            if let (Some(put_back), Ok(running)) = (&rt.persisted.put_back_version, Version::parse(&cfg.current_version))
                && Version::parse(put_back).is_ok_and(|v| running >= v)
            {
                rt.persisted.put_back_version = None;
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
            }
            if rt.persisted.unproven.is_none() && rt.persisted.downloaded.as_ref().is_some_and(is_running) {
                rt.persisted.unproven = Some(cfg.current_version.clone());
            }
            if rt.persisted.unproven != before {
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
            }
        }
        let Ok(running) = Version::parse(&cfg.current_version) else {
            return;
        };
        clean_old_version_dirs(&DataPaths::updates_dir(&self.home), &running);
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dl_ver_str) = rt.persisted.downloaded.clone() {
            let is_newer = Version::parse(&dl_ver_str).is_ok_and(|v| v > running);
            if !is_newer {
                let folder = DataPaths::updates_dir(&self.home).join(&dl_ver_str);
                if folder.exists() {
                    let _ = fs::remove_dir_all(&folder);
                }
                AgentLog::info(&format!(
                    "update cleanup: removed stale folder for version {dl_ver_str} (running {})",
                    cfg.current_version
                ));
                rt.persisted.downloaded = None;
                if rt.state == "ready" {
                    rt.state = "idle".to_string();
                }
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
            }
        }

        if let Some(ref fv_str) = rt.persisted.failed_version
            && Version::parse(fv_str).is_ok_and(|fv| running >= fv)
        {
            AgentLog::info(&format!(
                "update: clearing failure state for {fv_str} (running {})",
                cfg.current_version
            ));
            rt.persisted.failed_version = None;
            rt.persisted.failed_count = 0;
            rt.persisted.failed_at = None;
            if rt.state == "error" && rt.install_error {
                let next_state = if rt.persisted.downloaded.is_some()
                    && rt
                        .persisted
                        .latest
                        .as_ref()
                        .is_none_or(|l| Some(l.version.as_str()) == rt.persisted.downloaded.as_deref())
                {
                    "ready"
                } else {
                    "idle"
                };
                rt.settle(next_state, None);
            }
            let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
        }
    }

    pub(crate) fn fence(&self) -> &Arc<SetupFence> {
        &self.fence
    }

    pub(crate) fn is_setup_late(&self, limit: Duration) -> bool {
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.state == "applying" && rt.launched.is_some_and(|t| t.elapsed() >= limit)
    }

    pub fn is_applying(&self) -> bool {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state
            == "applying"
    }

    pub fn status(&self, auto_enabled: bool) -> UpdateStatus {
        let cfg = self.effective_config();
        let now = cfg.now_override.unwrap_or_else(Utc::now);
        let st = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            self.build_status(&cfg, &rt, auto_enabled, now)
        };
        self.with_metered_wait(st)
    }

    pub fn check(&self, auto_enabled: bool, ct: &CancelToken) -> Result<UpdateStatus, AgentError> {
        let now = self
            .effective_config()
            .now_override
            .unwrap_or_else(Utc::now);
        self.check_at(now, auto_enabled, ct)
    }

    pub fn check_at(
        &self,
        now: DateTime<Utc>,
        auto_enabled: bool,
        ct: &CancelToken,
    ) -> Result<UpdateStatus, AgentError> {
        if ct.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        let cfg = self.effective_config();
        if cfg.is_eval() {
            return Err(AgentError::InvalidOperation(EVAL_BUILD_REASON.to_string()));
        }
        let outcome = self.run_feed_check(&cfg, now, ct);

        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(outcome, CheckOutcome::Cancelled) {
            AgentLog::info("update check cancelled");
            return Err(AgentError::Cancelled);
        }

        if let Ok(running) = Version::parse(&cfg.current_version)
            && let Some(ref fv_str) = rt.persisted.failed_version
            && Version::parse(fv_str).is_ok_and(|fv| running >= fv)
        {
            rt.persisted.failed_version = None;
            rt.persisted.failed_count = 0;
            rt.persisted.failed_at = None;
            let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
        }

        let is_running =
            rt.state == "applying" || self.update_downloading.load(Ordering::Acquire);
        let keep_install_error = |rt: &RuntimeState, latest: Option<&str>| {
            rt.state == "error"
                && rt.install_error
                && latest.is_some()
                && rt.persisted.failed_version.as_deref() == latest
        };

        match outcome {
            CheckOutcome::Cancelled => unreachable!(),
            CheckOutcome::NoRelease => {
                AgentLog::info(&format!(
                    "update check: no release found (current={})",
                    cfg.current_version
                ));
                rt.persisted.last_check = Some(now);
                rt.persisted.latest = None;
                if !is_running {
                    let next_state = if rt.persisted.downloaded.is_some() {
                        "ready"
                    } else {
                        "idle"
                    };
                    rt.settle(next_state, None);
                }
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
            }
            CheckOutcome::Unverifiable {
                version,
                notes_url,
                published_at,
            } => {
                let ver_str = version.to_string();
                AgentLog::info(&format!(
                    "update check: latest={ver_str} current={} (no release key)",
                    cfg.current_version
                ));
                rt.persisted.last_check = Some(now);
                rt.persisted.latest = Some(PersistedLatest {
                    version: ver_str.clone(),
                    notes_url,
                    published_at,
                    installer_bytes: None,
                    signed_by: None,
                    emergency: None,
                });
                if !is_running && !keep_install_error(&rt, Some(&ver_str)) {
                    rt.settle("idle", None);
                }
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
            }
            CheckOutcome::Verified(rel) => {
                let ver_str = rel.version.to_string();
                AgentLog::info(&format!(
                    "update check: verified latest={ver_str} current={}",
                    cfg.current_version
                ));
                rt.persisted.last_check = Some(now);
                rt.persisted.latest = Some(rel.latest());
                rt.is_checked = true;
                if rt.persisted.is_put_back(&ver_str) && self.is_published_again(&rel) {
                    AgentLog::info(&format!("update check: {ver_str} was published again; it may be installed by itself"));
                    rt.persisted.put_back_version = None;
                }
                if !is_running && rt.persisted.downloaded.as_deref() == Some(ver_str.as_str()) && self.is_published_again(&rel) {
                    AgentLog::info(&format!("update check: {ver_str} was published again; the downloaded files are of the old one"));
                    rt.persisted.downloaded = None;
                    if rt.persisted.failures(&ver_str) > 0 {
                        rt.persisted.failed_version = None;
                        rt.persisted.failed_count = 0;
                        rt.persisted.failed_at = None;
                    }
                }
                if !is_running && !keep_install_error(&rt, Some(&ver_str)) {
                    let next_state = if rt.persisted.downloaded.as_deref() == Some(ver_str.as_str()) {
                        "ready"
                    } else {
                        "idle"
                    };
                    rt.settle(next_state, None);
                }
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
            }
            CheckOutcome::Rejected(reason) => {
                AgentLog::warn(&format!("update check rejected: {reason}"));
                if !is_running {
                    rt.settle("error", Some(reason));
                }
            }
            CheckOutcome::Offline => {
                AgentLog::warn("update check failed: offline");
                if !is_running {
                    rt.settle("error", Some(OFFLINE_ERROR.to_string()));
                }
            }
        }
        let st = self.build_status(&cfg, &rt, auto_enabled, now);
        drop(rt);
        Ok(self.with_metered_wait(st))
    }

    fn is_published_again(&self, rel: &VerifiedRelease) -> bool {
        let stored = DataPaths::updates_dir(&self.home).join(rel.version.to_string()).join(UPDATE_JSON);
        fs::read(stored).is_ok_and(|bytes| bytes != rel.manifest_bytes)
    }

    pub fn download(
        &self,
        emit: &mut dyn FnMut(UpdateProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        let now = self
            .effective_config()
            .now_override
            .unwrap_or_else(Utc::now);
        self.download_on(&NewModels { metered: false, later: false, by_user: true, tell: &|_, _, _| true }, now, emit, ct)
    }

    #[doc(hidden)]
    pub fn download_at(
        &self,
        now: DateTime<Utc>,
        emit: &mut dyn FnMut(UpdateProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        self.download_on(&NewModels { metered: false, later: false, by_user: false, tell: &|_, _, _| true }, now, emit, ct)
    }

    fn download_on(
        &self,
        new: &NewModels<'_>,
        now: DateTime<Utc>,
        emit: &mut dyn FnMut(UpdateProgress),
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        let metered = new.metered;
        let cfg = self.effective_config();
        if let Some(reason) = cfg.install_refusal() {
            return Err(AgentError::InvalidOperation(reason.to_string()));
        }
        if self.models_downloading.load(Ordering::Acquire) {
            return Err(AgentError::InvalidOperation(
                CommandProcessor::ERR_MODELS_RUNNING_FOR_UPDATE.to_string(),
            ));
        }
        if self
            .update_downloading
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(AgentError::InvalidOperation(
                CommandProcessor::ERR_UPDATE_BUSY.to_string(),
            ));
        }
        let mut flag_guard = Some(FlagGuard {
            flag: &self.update_downloading,
        });
        if self.is_applying() {
            return Err(AgentError::InvalidOperation(
                "Update is already being installed.".to_string(),
            ));
        }
        if self.models_downloading.load(Ordering::Acquire) {
            return Err(AgentError::InvalidOperation(
                CommandProcessor::ERR_MODELS_RUNNING_FOR_UPDATE.to_string(),
            ));
        }

        self.set_state("checking", None);
        let sink = UpdateProgressSink::new(emit);
        sink.emit_now(UpdateProgress {
            phase: "checking".to_string(),
            done_bytes: 0,
            total_bytes: 0,
            error: None,
        });

        if ct.is_cancelled() {
            self.set_state("idle", None);
            sink.emit_now(UpdateProgress {
                phase: "cancelled".to_string(),
                done_bytes: 0,
                total_bytes: 0,
                error: None,
            });
            return Ok(());
        }

        let running = Version::parse(&cfg.current_version).map_err(|e| {
            AgentError::Other(format!("invalid running version '{}': {e}", cfg.current_version))
        })?;

        let rel = match self.run_feed_check(&cfg, now, ct) {
            CheckOutcome::Cancelled => {
                AgentLog::info("update download cancelled during check");
                self.set_state("idle", None);
                sink.emit_now(UpdateProgress {
                    phase: "cancelled".to_string(),
                    done_bytes: 0,
                    total_bytes: 0,
                    error: None,
                });
                return Ok(());
            }
            CheckOutcome::Verified(r) => *r,
            CheckOutcome::Offline => {
                AgentLog::warn("update download failed: offline");
                self.set_state("error", Some(OFFLINE_ERROR.to_string()));
                sink.emit_now(UpdateProgress {
                    phase: "offline".to_string(),
                    done_bytes: 0,
                    total_bytes: 0,
                    error: Some(OFFLINE_ERROR.to_string()),
                });
                return Ok(());
            }
            CheckOutcome::Rejected(reason) => {
                AgentLog::warn(&format!("update download rejected: {reason}"));
                self.set_state("error", Some(reason.clone()));
                sink.emit_now(UpdateProgress {
                    phase: "failed".to_string(),
                    done_bytes: 0,
                    total_bytes: 0,
                    error: Some(reason),
                });
                return Ok(());
            }
            CheckOutcome::NoRelease => {
                let msg = "No update release found.".to_string();
                AgentLog::info("update download: no release found");
                self.set_state("idle", None);
                sink.emit_now(UpdateProgress {
                    phase: "failed".to_string(),
                    done_bytes: 0,
                    total_bytes: 0,
                    error: Some(msg),
                });
                return Ok(());
            }
            CheckOutcome::Unverifiable { .. } => {
                self.set_state("error", Some(NO_KEY_REASON.to_string()));
                sink.emit_now(UpdateProgress {
                    phase: "failed".to_string(),
                    done_bytes: 0,
                    total_bytes: 0,
                    error: Some(NO_KEY_REASON.to_string()),
                });
                return Ok(());
            }
        };

        if rel.version <= running {
            let msg = "No newer update is available.".to_string();
            AgentLog::info(&format!(
                "update download refused: latest={} not newer than running={running}",
                rel.version
            ));
            {
                let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                rt.persisted.last_check = Some(now);
                rt.persisted.latest = Some(rel.latest());
                rt.settle("idle", None);
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
            }
            sink.emit_now(UpdateProgress {
                phase: "failed".to_string(),
                done_bytes: 0,
                total_bytes: 0,
                error: Some(msg),
            });
            return Ok(());
        }

        let ver_str = rel.version.to_string();
        let updates_root = DataPaths::updates_dir(&self.home);
        if let Err(e) = fs::create_dir_all(&updates_root) {
            let msg = format!("Could not prepare updates folder: {e}");
            AgentLog::warn(&format!("update download failed: {msg}"));
            self.set_state("error", Some(msg.clone()));
            sink.emit_now(UpdateProgress {
                phase: "failed".to_string(),
                done_bytes: 0,
                total_bytes: rel.manifest.size,
                error: Some(msg),
            });
            return Ok(());
        }

        clean_other_version_dirs(&updates_root, &ver_str);
        {
            let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if rt.persisted.downloaded.as_ref().is_some_and(|d| *d != ver_str) {
                rt.persisted.downloaded = None;
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
            }
        }

        let ver_dir = updates_root.join(&ver_str);
        if let Err(e) = fs::create_dir_all(&ver_dir) {
            let msg = format!("Could not create update folder: {e}");
            AgentLog::warn(&format!("update download failed: {msg}"));
            self.set_state("error", Some(msg.clone()));
            sink.emit_now(UpdateProgress {
                phase: "failed".to_string(),
                done_bytes: 0,
                total_bytes: rel.manifest.size,
                error: Some(msg),
            });
            return Ok(());
        }

        if let Err(e) = fs::write(ver_dir.join(UPDATE_JSON), &rel.manifest_bytes)
            .and_then(|()| fs::write(ver_dir.join(UPDATE_SIG_JSON), &rel.sig_bytes))
        {
            let msg = format!("Could not write update manifest: {e}");
            AgentLog::warn(&format!("update download failed: {msg}"));
            self.set_state("error", Some(msg.clone()));
            sink.emit_now(UpdateProgress {
                phase: "failed".to_string(),
                done_bytes: 0,
                total_bytes: rel.manifest.size,
                error: Some(msg),
            });
            return Ok(());
        }

        let installer_path = ver_dir.join(&rel.manifest.installer);
        let part_path = part_path_for(&installer_path);
        let meta_path = part_meta_path_for(&installer_path);
        let part_meta = PartMeta {
            version: ver_str.clone(),
            url: rel.installer_url.clone(),
            size: rel.manifest.size,
            sha256: rel.manifest.sha256.to_ascii_lowercase(),
        };
        if load_part_meta(&meta_path).is_none_or(|old| !old.same_installer(&part_meta)) {
            if part_path.exists() {
                AgentLog::info(&format!(
                    "update download: discarding partial installer not matching version={ver_str}"
                ));
            }
            let _ = fs::remove_file(&part_path);
        }
        if let Err(e) = save_part_meta(&meta_path, &part_meta) {
            AgentLog::warn(&format!("update download: could not save resume info: {e}"));
        }
        let have_installer = fs::metadata(&installer_path).is_ok_and(|m| m.is_file() && m.len() == rel.manifest.size)
            && File::open(&installer_path)
                .and_then(|mut f| hash_open_file(&mut f))
                .is_ok_and(|h| ct_eq_str(&h, &rel.manifest.sha256));
        let part_len = if have_installer {
            rel.manifest.size
        } else {
            fs::metadata(&part_path).map_or(0, |m| m.len().min(rel.manifest.size))
        };

        AgentLog::info(&format!(
            "update download start: version={ver_str}, size={}",
            rel.manifest.size
        ));
        let latest = rel.latest();
        {
            let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt.metered_download = metered;
            if metered {
                rt.persisted.latest = Some(latest.clone());
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
            }
            rt.settle("downloading", None);
        }
        sink.init_progress(part_len, rel.manifest.size);
        sink.emit_now(UpdateProgress {
            phase: "downloading".to_string(),
            done_bytes: part_len,
            total_bytes: rel.manifest.size,
            error: None,
        });

        let downloader = make_installer_downloader(cfg.fast_retries);
        let max_received = rel.manifest.size.saturating_mul(MAX_METERED_LOADS);
        let cancel = || ct.is_cancelled() || (metered && sink.received() > max_received);
        let part_start = fs::metadata(&part_path).map_or(0, |m| m.len());
        let loaded = if have_installer {
            Ok(())
        } else {
            downloader.download_file(
                &rel.installer_url,
                &installer_path,
                rel.manifest.size,
                &rel.manifest.sha256,
                &sink,
                &cancel,
            )
        };
        let result = match loaded {
            Err(FetchError::Cancelled) if !ct.is_cancelled() => Err(FetchError::Io {
                context: format!("downloading {}", rel.installer_url),
                source: io::Error::other("the same bytes were loaded again and again"),
            }),
            r => r,
        };
        let received = sink.received();
        let loaded_twice =
            received > 0 && !fs::metadata(&part_path).is_ok_and(|m| m.len() == part_start + received);
        let wasted = match &result {
            Ok(()) | Err(FetchError::Cancelled) => false,
            Err(FetchError::Verify { .. }) => true,
            Err(_) => loaded_twice,
        };
        if metered && wasted {
            let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt.persisted.record_metered_failure(&ver_str);
            let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
        }
        let result = match result {
            Ok(()) => {
                sink.emit_now(UpdateProgress {
                    phase: "verifying".to_string(),
                    done_bytes: rel.manifest.size,
                    total_bytes: rel.manifest.size,
                    error: None,
                });
                let go_on = self.load_new_models(&installer_path, &rel.manifest, now, new, &sink, ct);
                if go_on { Ok(()) } else { Err(FetchError::Cancelled) }
            }
            r => r,
        };
        match result {
            Ok(()) => {
                let _ = fs::remove_file(&meta_path);
                {
                    let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    rt.persisted.last_check = Some(now);
                    rt.persisted.latest = Some(latest);
                    rt.denied_in_a_row = 0;
                    rt.persisted.downloaded = Some(ver_str.clone());
                    rt.settle("ready", None);
                    let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
                }
                AgentLog::info(&format!("update download done: version={ver_str}"));
                drop(flag_guard.take());
                sink.emit_now(UpdateProgress {
                    phase: "done".to_string(),
                    done_bytes: rel.manifest.size,
                    total_bytes: rel.manifest.size,
                    error: None,
                });
            }
            Err(FetchError::Cancelled) => {
                AgentLog::info(&format!("update download cancelled: version={ver_str}"));
                let (done, total) = sink.snapshot();
                self.set_state("idle", None);
                sink.emit_now(UpdateProgress {
                    phase: "cancelled".to_string(),
                    done_bytes: done,
                    total_bytes: total,
                    error: None,
                });
            }
            Err(FetchError::Offline) => {
                AgentLog::warn(&format!("update download offline: version={ver_str}"));
                let (done, total) = sink.snapshot();
                self.set_state("error", Some(OFFLINE_ERROR.to_string()));
                sink.emit_now(UpdateProgress {
                    phase: "offline".to_string(),
                    done_bytes: done,
                    total_bytes: total,
                    error: Some(OFFLINE_ERROR.to_string()),
                });
            }
            Err(e) => {
                let bad_bytes = matches!(e, FetchError::Verify { .. });
                if bad_bytes {
                    let _ = fs::remove_file(&part_path);
                    let _ = fs::remove_file(&meta_path);
                }
                if bad_bytes || sink.snapshot().0 >= rel.manifest.size {
                    let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    rt.persisted.record_failure(&ver_str, now);
                    let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
                }
                let msg = sanitize_fetch_error(&e);
                AgentLog::warn(&format!(
                    "update download failed: version={ver_str}, reason={msg}"
                ));
                let (done, total) = sink.snapshot();
                self.set_state("error", Some(msg.clone()));
                sink.emit_now(UpdateProgress {
                    phase: "failed".to_string(),
                    done_bytes: done,
                    total_bytes: total,
                    error: Some(msg),
                });
            }
        }
        Ok(())
    }

    pub fn apply(&self, auto_enabled: bool) -> Result<UpdateStatus, AgentError> {
        let now = self
            .effective_config()
            .now_override
            .unwrap_or_else(Utc::now);
        self.apply_on(now, auto_enabled, true)
    }

    pub fn apply_at(&self, now: DateTime<Utc>, auto_enabled: bool) -> Result<UpdateStatus, AgentError> {
        self.apply_on(now, auto_enabled, false)
    }

    fn apply_on(&self, now: DateTime<Utc>, auto_enabled: bool, by_user: bool) -> Result<UpdateStatus, AgentError> {
        let cfg = self.effective_config();
        let Some(ref v1) = cfg.trust_root else {
            return Err(AgentError::InvalidOperation(NO_KEY_REASON.to_string()));
        };
        if v1.is_eval() {
            return Err(AgentError::InvalidOperation(EVAL_BUILD_REASON.to_string()));
        }
        if self.models_downloading.load(Ordering::Acquire) {
            return Err(AgentError::InvalidOperation(
                CommandProcessor::ERR_MODELS_RUNNING_FOR_UPDATE.to_string(),
            ));
        }
        let running = Version::parse(&cfg.current_version).map_err(|e| {
            AgentError::Other(format!("invalid running version '{}': {e}", cfg.current_version))
        })?;
        self.settle_install(now);

        let (downloaded_ver, mut applying_guard) = {
            let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if rt.state == "applying" {
                return Err(AgentError::InvalidOperation(
                    "Update is already being installed.".to_string(),
                ));
            }
            if self.update_downloading.load(Ordering::Acquire) {
                return Err(AgentError::InvalidOperation(
                    CommandProcessor::ERR_UPDATE_BUSY.to_string(),
                ));
            }
            let Some(dl) = rt.persisted.downloaded.clone() else {
                return Err(AgentError::InvalidOperation(
                    "No downloaded update is ready to install.".to_string(),
                ));
            };
            if self.models_downloading.load(Ordering::Acquire) {
                return Err(AgentError::InvalidOperation(
                    CommandProcessor::ERR_MODELS_RUNNING_FOR_UPDATE.to_string(),
                ));
            }
            let prev_state = std::mem::replace(&mut rt.state, "applying".to_string());
            let prev_error = rt.error.take();
            let prev_install_error = std::mem::replace(&mut rt.install_error, false);
            (
                dl,
                ApplyingGuard {
                    runtime: &self.runtime,
                    prev_state,
                    prev_error,
                    prev_install_error,
                    armed: true,
                },
            )
        };

        let target_ver = Version::parse(&downloaded_ver).map_err(|_| {
            AgentError::InvalidOperation("Downloaded update version is invalid.".to_string())
        })?;
        if target_ver <= running {
            return Err(AgentError::InvalidOperation(
                "Downloaded update is not newer than the installed version.".to_string(),
            ));
        }

        let ver_dir = DataPaths::updates_dir(&self.home).join(&downloaded_ver);
        let guard = RefCell::new(&mut applying_guard);
        let broken = |msg: &str| {
            guard.borrow_mut().armed = false;
            self.discard_broken_download(&downloaded_ver, &ver_dir, now, msg)
        };
        let unreadable = |e: &io::Error, msg: &str| {
            if payload_is_gone(e) {
                return broken(msg);
            }
            if e.kind() == io::ErrorKind::PermissionDenied {
                let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                rt.denied_in_a_row += 1;
                if rt.denied_in_a_row >= MAX_DENIED_IN_A_ROW {
                    drop(rt);
                    return broken(msg);
                }
                guard.borrow_mut().armed = false;
                rt.settle("error", Some(msg.to_string()));
            }
            AgentError::InvalidOperation(msg.to_string())
        };
        let manifest_bytes = match fs::read(ver_dir.join(UPDATE_JSON)) {
            Ok(b) => b,
            Err(e) => return Err(unreadable(&e, "Downloaded update manifest is missing.")),
        };
        let sig_bytes = match fs::read(ver_dir.join(UPDATE_SIG_JSON)) {
            Ok(b) => b,
            Err(e) => return Err(unreadable(&e, "Downloaded update signature is missing.")),
        };
        if manifest_bytes.len() > MAX_MANIFEST_BYTES || sig_bytes.len() > MAX_SIG_BYTES {
            return Err(broken("Downloaded update manifest exceeds size limit."));
        }

        let trust = self
            .load_current_trust(v1, system_time_from_utc(now))
            .map_err(|e| AgentError::InvalidOperation(format!("Update verification failed: {e}")))?;
        if trust.expired {
            return Err(AgentError::InvalidOperation(
                "Update verification failed: trust file has expired".to_string(),
            ));
        }
        let channel = release_channel(&target_ver);
        let (manifest, _signed_by) =
            verify_update_manifest(&manifest_bytes, &sig_bytes, &trust, channel)
                .map_err(|e| broken(&format!("Update verification failed: {e}")))?;

        let manifest_ver = Version::parse(&manifest.version)
            .map_err(|_| broken("Update manifest version is invalid."))?;
        if manifest_ver != target_ver || manifest_ver <= running {
            return Err(broken("The downloaded update is not the expected version, or it is not newer than the installed version."));
        }
        if !is_valid_installer_name(&manifest.installer) || manifest.size > MAX_INSTALLER_BYTES {
            return Err(broken("Update manifest installer metadata is invalid."));
        }

        let installer_path = ver_dir.join(&manifest.installer);
        let mut file = match OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(&installer_path)
        {
            Ok(f) => f,
            Err(e) => return Err(unreadable(&e, "Downloaded installer could not be opened.")),
        };

        let meta = file.metadata().map_err(|_| {
            AgentError::InvalidOperation("Could not inspect downloaded installer.".to_string())
        })?;
        if !meta.is_file() || meta.len() != manifest.size {
            AgentLog::warn(&format!(
                "update apply refused: installer size mismatch for version={downloaded_ver}"
            ));
            drop(file);
            return Err(broken("Downloaded installer failed verification."));
        }

        let actual_sha = hash_open_file(&mut file).map_err(|_| {
            AgentError::InvalidOperation("Could not verify downloaded installer.".to_string())
        })?;
        if !ct_eq_str(&actual_sha, &manifest.sha256) {
            AgentLog::warn(&format!(
                "update apply refused: installer hash mismatch for version={downloaded_ver}"
            ));
            drop(file);
            return Err(broken("Downloaded installer failed verification."));
        }

        {
            let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt.denied_in_a_row = 0;
            rt.persisted.install_started = Some(InstallStarted { version: downloaded_ver.clone(), at: now });
            rt.persisted.counted_without_report = None;
            let saved = save_state(&updates_state_path(&self.home), &rt.persisted);
            if let Err(e) = &saved
                && by_user
            {
                AgentLog::warn(&format!("update apply: its start could not be saved ({e}); the user asked for it, so it goes on"));
            } else if let Err(e) = saved {
                rt.persisted.install_started = None;
                AgentLog::warn(&format!("update apply refused: its start could not be saved: {e}"));
                return Err(AgentError::InvalidOperation(format!("The start of the installation could not be saved: {e}")));
            }
            rt.is_watched = true;
            rt.launched = Some(Instant::now());
        }
        let launch_res = if let Some(ref hook) = cfg.launcher {
            hook(&installer_path, &setup_args(by_user))
        } else {
            launch_installer_detached(&installer_path, &ver_dir, &setup_args(by_user)).map(Some)
        };
        drop(file);

        let proc_handle = match launch_res {
            Ok(h) => {
                applying_guard.armed = false;
                h
            }
            Err(e) => {
                applying_guard.armed = false;
                AgentLog::warn(&format!(
                    "update apply failed to start installer for version={downloaded_ver}: {e}"
                ));
                let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                rt.state = "error".to_string();
                let err_msg = format!("Could not start the installer: {e}");
                rt.persisted.note_not_installed(&downloaded_ver, &cfg.current_version, &err_msg, now);
                rt.error = Some(err_msg);
                rt.install_error = true;
                rt.is_watched = false;
                rt.persisted.install_started = None;
                rt.persisted.record_failure(&downloaded_ver, Utc::now());
                let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
                return Err(AgentError::InvalidOperation(format!(
                    "Could not start the installer: {e}"
                )));
            }
        };

        AgentLog::info(&format!(
            "update apply started installer: version={downloaded_ver}"
        ));

        if let Some(h) = proc_handle {
            let runtime = Arc::clone(&self.runtime);
            let home = self.home.clone();
            let version = downloaded_ver.clone();
            let running = cfg.current_version.clone();
            let fence = self.fence.clone();
            let wrapper = ProcessHandle(h);
            let _ = std::thread::Builder::new()
                .name("br-installer-watcher".to_string())
                .spawn(move || watch_installer(&wrapper, &runtime, &fence, &home, &version, &running));
        }

        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.build_status(&cfg, &rt, auto_enabled, now))
    }

    fn discard_broken_download(
        &self,
        version: &str,
        ver_dir: &Path,
        now: DateTime<Utc>,
        msg: &str,
    ) -> AgentError {
        AgentLog::warn(&format!(
            "update {version}: the downloaded files are gone or damaged, downloading again later: {msg}"
        ));
        let _ = fs::remove_dir_all(ver_dir);
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.denied_in_a_row = 0;
        rt.persisted.downloaded = None;
        rt.persisted.record_failure(version, now);
        rt.persisted.record_metered_failure(version);
        rt.settle("error", Some(msg.to_string()));
        rt.install_error = true;
        let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
        AgentError::InvalidOperation(msg.to_string())
    }

    #[doc(hidden)]
    pub fn auto_step(
        &self,
        now: DateTime<Utc>,
        idle_ms: i64,
        is_busy: bool,
        auto_enabled: bool,
        ct: &CancelToken,
    ) -> AutoStepOutcome {
        self.auto_step_with(now, &|| (idle_ms, is_busy), auto_enabled, &|_, _| {}, ct)
    }

    pub fn auto_step_with(
        &self,
        now: DateTime<Utc>,
        idle_and_busy: &dyn Fn() -> (i64, bool),
        auto_enabled: bool,
        on_metered_download: &dyn Fn(&str, u64),
        ct: &CancelToken,
    ) -> AutoStepOutcome {
        self.auto_step_telling(now, idle_and_busy, auto_enabled, on_metered_download, &|_, _, _| true, ct)
    }

    pub fn auto_step_telling(
        &self,
        now: DateTime<Utc>,
        idle_and_busy: &dyn Fn() -> (i64, bool),
        auto_enabled: bool,
        on_metered_download: &dyn Fn(&str, u64),
        on_new_models: &dyn Fn(&str, u64, u64) -> bool,
        ct: &CancelToken,
    ) -> AutoStepOutcome {
        let step = AutoStep {
            idle_and_busy,
            on_metered_download,
            on_new_models,
            may_cut_in: &|| !idle_and_busy().1,
            tell_urgent: &|_, _| true,
        };
        self.auto_step_as(now, auto_enabled, &step, ct)
    }

    // PRIVACY: `idle_and_busy` is asked again right before the install, because a check or download before it can take minutes.
    pub fn auto_step_as(&self, now: DateTime<Utc>, auto_enabled: bool, step: &AutoStep<'_>, ct: &CancelToken) -> AutoStepOutcome {
        let AutoStep { idle_and_busy, on_metered_download, on_new_models, .. } = *step;
        if !auto_enabled || !self.can_install() || ct.is_cancelled() {
            return AutoStepOutcome::Disabled;
        }

        self.settle_install(now);
        self.take_late_report();
        {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if rt.state == "applying" {
                return AutoStepOutcome::Deferred;
            }
        }

        let need_check = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            match rt.persisted.last_check {
                None => true,
                Some(last) => last > now || now.signed_duration_since(last) >= ChronoDuration::hours(AUTO_CHECK_AGE_HOURS),
            }
        };

        if need_check && let Err(e) = self.check_at(now, auto_enabled, ct) {
            AgentLog::warn(&format!("auto-update check failed: {e}"));
            return AutoStepOutcome::Failed;
        }
        let is_checked = self.runtime.lock().unwrap_or_else(|e| e.into_inner()).is_checked;
        if !need_check && !is_checked && self.offer(auto_enabled).is_some() {
            let _ = self.check_at(now, auto_enabled, ct);
        }

        let status = self.status(auto_enabled);
        if !status.available || !status.can_install {
            return AutoStepOutcome::NoUpdate;
        }

        let urgent = self.cuts_in();
        let latest_ver = status.latest_version.clone();
        let already_downloaded = latest_ver.is_some() && status.downloaded_version == latest_ver;

        {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if latest_ver.as_deref().is_some_and(|v| rt.persisted.is_put_back(v)) {
                return AutoStepOutcome::Deferred;
            }
            if let (Some(target), Some(failed_ver)) = (&latest_ver, &rt.persisted.failed_version)
                && target == failed_ver
                && let Some(failed_at) = rt.persisted.failed_at
            {
                let backoff = failure_backoff(rt.persisted.failed_count);
                if failed_at <= now && now < failed_at + backoff {
                    return AutoStepOutcome::Deferred;
                }
            }
        }
        if let Some(u) = &urgent {
            self.tell_urgent_once(u, step.tell_urgent);
        }
        if !already_downloaded {
            if urgent.is_none() && idle_and_busy().1 {
                return AutoStepOutcome::Deferred;
            }
            let metered = self.metered.is_metered();
            if metered && self.waits_when_metered(latest_ver.as_deref()) {
                AgentLog::info("auto-update: the download waits for an unmetered connection");
                return AutoStepOutcome::Deferred;
            }
            if !metered
                && urgent.is_none()
                && !self.installed_key_revoked()
                && latest_ver.as_deref().is_some_and(|v| self.is_model_notice_held(v, now, on_new_models))
            {
                return AutoStepOutcome::Deferred;
            }
            let mut last_phase = String::new();
            let notice_waits = Cell::new(false);
            let (res, stopped) = if urgent.is_some() {
                let new = NewModels { metered, later: true, by_user: false, tell: on_new_models };
                (self.download_on(&new, now, &mut |p| last_phase = p.phase, ct), false)
            } else if metered {
                let mut emit = |p: UpdateProgress| {
                    if p.phase == "downloading"
                        && last_phase != "downloading"
                        && let Some(version) = self.untold_metered_version()
                    {
                        on_metered_download(&version, p.total_bytes);
                    }
                    last_phase = p.phase;
                };
                let new = NewModels { metered: true, later: false, by_user: false, tell: on_new_models };
                (self.download_on(&new, now, &mut emit, ct), false)
            } else {
                let tell = |v: &str, app: u64, models: u64| {
                    let told = on_new_models(v, app, models);
                    notice_waits.set(!told);
                    told
                };
                let new = NewModels { metered: false, later: false, by_user: false, tell: &tell };
                self.metered
                    .run_unmetered("update", ct, |ct| self.download_on(&new, now, &mut |p| last_phase = p.phase, ct))
            };
            if let Err(e) = res {
                AgentLog::warn(&format!("auto-update download refused: {e}"));
                return AutoStepOutcome::Deferred;
            }
            if stopped && last_phase == "cancelled" {
                if self.installed_key_revoked() {
                    return self.auto_step_as(now, auto_enabled, step, ct);
                }
                return AutoStepOutcome::Deferred;
            }
            if notice_waits.get() && last_phase == "cancelled" {
                return AutoStepOutcome::Deferred;
            }
            if last_phase != "done" {
                return AutoStepOutcome::Failed;
            }
        }

        if let Some(u) = self.cuts_in() {
            self.tell_urgent_once(&u, step.tell_urgent);
            if ct.is_cancelled() || !(step.may_cut_in)() {
                return AutoStepOutcome::WaitsForWork;
            }
            self.note_urgent_install(Some(UrgentInstall { version: u.version, reason: u.reason }));
            return match self.apply_at(now, auto_enabled) {
                Ok(_) => AutoStepOutcome::Applied,
                Err(e) => {
                    self.note_urgent_install(None);
                    AgentLog::warn(&format!("auto-update apply failed: {e}"));
                    AutoStepOutcome::Failed
                }
            };
        }

        let (idle_ms, is_busy) = idle_and_busy();
        if idle_ms < AUTO_IDLE_THRESHOLD_MS || is_busy || ct.is_cancelled() {
            return if already_downloaded {
                AutoStepOutcome::Deferred
            } else {
                AutoStepOutcome::Downloaded
            };
        }

        if let Some(u) = self.urgent() {
            self.note_urgent_install(Some(UrgentInstall { version: u.version, reason: u.reason }));
        }
        match self.apply_at(now, auto_enabled) {
            Ok(_) => AutoStepOutcome::Applied,
            Err(e) => {
                AgentLog::warn(&format!("auto-update apply failed: {e}"));
                AutoStepOutcome::Failed
            }
        }
    }

    fn untold_metered_version(&self) -> Option<String> {
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let version = rt.persisted.latest.as_ref()?.version.clone();
        AgentLog::info(&format!(
            "auto-update: {version} replaces a withdrawn signing key and downloads on a metered connection"
        ));
        (rt.persisted.metered_notice_version.as_deref() != Some(version.as_str())).then_some(version)
    }

    pub fn metered_notice_told(&self, version: &str) {
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.persisted.metered_notice_version = Some(version.to_string());
        let _ = save_state(&updates_state_path(&self.home), &rt.persisted);
    }

    pub fn is_downloaded(&self, version: &str) -> Option<bool> {
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if !rt.metered_download || rt.persisted.latest.as_ref().is_none_or(|l| l.version != version) {
            return None;
        }
        if rt.persisted.downloaded.as_deref() == Some(version) {
            Some(true)
        } else {
            (rt.state == "downloading").then_some(false)
        }
    }

    fn effective_config(&self) -> EffectiveConfig {
        if let Some(tc) = self
            .test_config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return EffectiveConfig {
                feed_url: tc.feed_url,
                allowed_prefix: tc.allowed_prefix,
                trust_root: tc.trust_root,
                current_version: tc
                    .current_version
                    .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string()),
                fast_retries: tc.fast_retries,
                launcher: tc.launcher,
                now_override: tc.now_override,
            };
        }
        EffectiveConfig {
            feed_url: PROD_FEED_URL.to_string(),
            allowed_prefix: PROD_ALLOWED_PREFIX.to_string(),
            trust_root: br_integrity::embedded_trust_root(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            fast_retries: false,
            launcher: None,
            now_override: None,
        }
    }

    fn set_state(&self, state: &str, error: Option<String>) {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .settle(state, error);
    }

    fn load_current_trust(
        &self,
        v1: &TrustRoot,
        now: SystemTime,
    ) -> Result<VerifiedTrust, br_integrity::IntegrityError> {
        let trust_dir = v1.local_trust_dir(&self.home);
        let mut on_error = |ver: u64, reason: &str| {
            AgentLog::warn(&format!("ignored stored trust v{ver}: {reason}"));
        };
        let effective = match &self.install_dir {
            Some(dir) if dir.is_dir() => {
                br_integrity::load_trust_from_dirs(v1, &trust_dir, dir, now, &mut on_error)?
            }
            _ => br_integrity::load_trust_from_dir(v1, Some(&trust_dir), now, &mut on_error)?,
        };
        self.refresh_installed_key_revoked(&effective);
        Ok(effective)
    }

    fn refresh_installed_key_revoked(&self, trust: &VerifiedTrust) {
        if let Some(ref dir) = self.install_dir
            && let Ok(signed_by) = br_integrity::read_install_signer(dir, trust)
        {
            self.installed_key_revoked
                .store(signed_by.revoked_warning, Ordering::Release);
        }
    }

    fn installed_signer_owner(&self, trust: &VerifiedTrust) -> Option<String> {
        if let Some(ref dir) = self.install_dir
            && let Ok(signed_by) = br_integrity::read_install_signer(dir, trust)
            && !signed_by.owner.is_empty()
        {
            return Some(signed_by.owner);
        }
        br_integrity::startup_signed_by()
    }

    fn build_status(
        &self,
        cfg: &EffectiveConfig,
        rt: &RuntimeState,
        auto_enabled: bool,
        now: DateTime<Utc>,
    ) -> UpdateStatus {
        let reason = cfg.install_refusal().map(str::to_string);
        let can_install = reason.is_none();
        let no_updates = RuntimeState { state: "idle".to_string(), ..Default::default() };
        let rt = if cfg.is_eval() { &no_updates } else { rt };
        let running = Version::parse(&cfg.current_version).ok();
        let latest_version = rt.persisted.latest.as_ref().map(|l| l.version.clone());
        let available = match (&running, &latest_version) {
            (Some(cur), Some(lat)) => Version::parse(lat).is_ok_and(|v| v > *cur),
            _ => false,
        };
        let downloaded_version = match (&running, &rt.persisted.downloaded) {
            (Some(cur), Some(dl)) if Version::parse(dl).is_ok_and(|v| v > *cur) => Some(dl.clone()),
            _ => None,
        };

        let now_sys = system_time_from_utc(now);
        let (trust_version, trust_expires, trust_expiring_soon, installed_signed_by) =
            match cfg.trust_root.as_ref().and_then(|v1| self.load_current_trust(v1, now_sys).ok()) {
                Some(vt) => {
                    let expiring_soon = is_trust_expiring_soon(&vt.trust.expires, now_sys);
                    let owner = self.installed_signer_owner(&vt);
                    (
                        Some(vt.trust.version),
                        Some(vt.trust.expires),
                        expiring_soon,
                        owner,
                    )
                }
                None => (None, None, false, br_integrity::startup_signed_by()),
            };

        let latest_signed_by = rt
            .persisted
            .latest
            .as_ref()
            .and_then(|l| l.signed_by.clone());

        UpdateStatus {
            current_version: cfg.current_version.clone(),
            latest_version,
            available,
            can_install,
            reason,
            notes_url: rt
                .persisted
                .latest
                .as_ref()
                .and_then(|l| l.notes_url.clone()),
            published_at: rt.persisted.latest.as_ref().and_then(|l| l.published_at),
            installer_bytes: rt.persisted.latest.as_ref().and_then(|l| l.installer_bytes),
            state: rt.state.clone(),
            downloaded_version,
            last_check: rt.persisted.last_check,
            auto: auto_enabled,
            error: rt.error.clone(),
            trust_version,
            trust_expires,
            trust_expiring_soon,
            installed_signed_by,
            latest_signed_by,
            waits_for_unmetered: false,
            metered_download: rt.metered_download,
            model_bytes: rt
                .persisted
                .models_bytes
                .filter(|_| available && rt.persisted.models_version == rt.persisted.latest.as_ref().map(|l| l.version.clone())),
            last_result: rt.persisted.result.as_ref().map(|r| r.info.clone()).filter(|r| {
                (same_version(&r.version, &cfg.current_version) && same_version(&r.running, &r.version))
                    || (!r.successful && Version::parse(&r.version).ok().zip(running.clone()).is_some_and(|(v, cur)| v > cur))
            }),
        }
    }

    fn fetch_trust_chain(
        &self,
        cfg: &EffectiveConfig,
        v1: &TrustRoot,
        dl: &Downloader,
        asset_headers: &[(&str, &str)],
        now_sys: SystemTime,
        cancel: &dyn Fn() -> bool,
    ) -> Result<VerifiedTrust, TrustFetchErr> {
        let initial = self
            .load_current_trust(v1, now_sys)
            .map_err(|e| TrustFetchErr::InvalidRoot(e.to_string()))?;
        let mut current = initial.trust;
        let trust_dir = v1.local_trust_dir(&self.home);
        let trust_prefix = format!("{}download/trust/", cfg.allowed_prefix);
        let stem = v1.remote_trust_stem();

        for _ in 0..MAX_TRUST_STEPS_PER_CHECK {
            let Some(next_ver) = current.version.checked_add(1) else {
                break;
            };
            let json_url = format!("{trust_prefix}{stem}-{next_ver}.json");
            let sig_url = format!("{trust_prefix}{stem}-{next_ver}.sig.json");
            if !json_url.starts_with(&cfg.allowed_prefix)
                || !sig_url.starts_with(&cfg.allowed_prefix)
            {
                AgentLog::warn(&format!(
                    "trust fetch v{next_ver} skipped: URL outside allowed release host"
                ));
                break;
            }

            let trust_bytes = match dl.get_bytes_cancellable(
                &json_url,
                MAX_TRUST_BYTES,
                asset_headers,
                cancel,
            ) {
                Ok(b) => b,
                Err(FetchError::Http { status: 404, .. }) => break,
                Err(FetchError::Cancelled) => return Err(TrustFetchErr::Cancelled),
                Err(e) => {
                    AgentLog::warn(&format!(
                        "trust fetch v{next_ver} failed: {}",
                        sanitize_fetch_error(&e)
                    ));
                    break;
                }
            };

            let sig_bytes = match dl.get_bytes_cancellable(
                &sig_url,
                MAX_SIG_BYTES,
                asset_headers,
                cancel,
            ) {
                Ok(b) => b,
                Err(FetchError::Http { status: 404, .. }) => {
                    AgentLog::warn(&format!(
                        "trust fetch v{next_ver} failed: missing trust-{next_ver}.sig.json"
                    ));
                    break;
                }
                Err(FetchError::Cancelled) => return Err(TrustFetchErr::Cancelled),
                Err(e) => {
                    AgentLog::warn(&format!(
                        "trust fetch v{next_ver} signature failed: {}",
                        sanitize_fetch_error(&e)
                    ));
                    break;
                }
            };

            let sig_file = match SigFile::from_bytes(&sig_bytes) {
                Ok(s) => s,
                Err(e) => {
                    AgentLog::warn(&format!("trust v{next_ver} signature rejected: {e}"));
                    break;
                }
            };

            match verify_next(&current, &trust_bytes, &sig_file) {
                Ok(next_trust)
                    if parse_rfc3339_utc(&next_trust.expires).is_ok_and(|exp| now_sys >= exp)
                        && parse_rfc3339_utc(&current.expires).is_ok_and(|exp| now_sys < exp) =>
                {
                    AgentLog::warn(&format!(
                        "trust v{next_ver} has already expired ({}); keeping v{}",
                        next_trust.expires, current.version
                    ));
                    break;
                }
                Ok(next_trust) => {
                    let json_path = trust_dir.join(format!("trust-{next_ver}.json"));
                    let sig_path = trust_dir.join(format!("trust-{next_ver}.sig.json"));
                    if let Err(e) = atomic_file::write(&json_path, &trust_bytes)
                        .and_then(|()| atomic_file::write(&sig_path, &sig_bytes))
                    {
                        AgentLog::warn(&format!(
                            "trust v{next_ver} verified but could not be stored: {e}; keeping v{}",
                            current.version
                        ));
                        break;
                    } else {
                        AgentLog::info(&format!(
                            "trust updated to v{next_ver} (expires {})",
                            next_trust.expires
                        ));
                    }
                    current = next_trust;
                }
                Err(e) => {
                    AgentLog::warn(&format!("trust v{next_ver} rejected: {e}"));
                    break;
                }
            }
        }

        let expired = parse_rfc3339_utc(&current.expires)
            .map(|exp| now_sys >= exp)
            .unwrap_or(true);
        let verified = VerifiedTrust {
            trust: current,
            expired,
        };
        self.refresh_installed_key_revoked(&verified);
        Ok(verified)
    }

    // PRIVACY: a mark that is missing, late, damaged or not signed with a key that is good for updates now changes nothing: the release stays a normal update, unless a check before this one read a mark for the same update.json that is still good.
    #[allow(clippy::too_many_arguments)]
    fn fetch_emergency(
        &self,
        cfg: &EffectiveConfig,
        rel: &GhRelease,
        update_json: &[u8],
        trust: &VerifiedTrust,
        channel: &str,
        dl: &Downloader,
        headers: &[(&str, &str)],
        cancel: &dyn Fn() -> bool,
    ) -> Option<SignedMark> {
        self.read_emergency(cfg, rel, update_json, trust, channel, dl, headers, cancel).or_else(|| {
            let known = {
                let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                rt.persisted.latest.as_ref()?.emergency.clone()?
            };
            verify_emergency_manifest(&known.bytes, &known.sig, update_json, trust, channel).ok()?;
            AgentLog::info(&format!("update check: {} stays urgent, its mark was read before", known.mark.version));
            Some(known)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn read_emergency(
        &self,
        cfg: &EffectiveConfig,
        rel: &GhRelease,
        update_json: &[u8],
        trust: &VerifiedTrust,
        channel: &str,
        dl: &Downloader,
        headers: &[(&str, &str)],
        cancel: &dyn Fn() -> bool,
    ) -> Option<SignedMark> {
        let url = |name: &str| {
            rel.assets
                .iter()
                .find(|a| a.name == name)
                .map(|a| a.browser_download_url.as_str())
                .filter(|u| u.starts_with(&cfg.allowed_prefix))
        };
        let mark = url(EMERGENCY_JSON)?;
        let sig = url(cfg.trust_root.as_ref()?.emergency_sig_asset())?;
        let get = |u: &str, max| dl.get_bytes_cancellable(u, max, headers, cancel).map_err(|e| sanitize_fetch_error(&e));
        let read = get(mark, MAX_EMERGENCY_BYTES)
            .and_then(|m| get(sig, MAX_SIG_BYTES).map(|s| (m, s)))
            .and_then(|(m, s)| {
                let (mark, _) = verify_emergency_manifest(&m, &s, update_json, trust, channel).map_err(|e| e.to_string())?;
                Ok(SignedMark { mark, bytes: m, sig: s })
            });
        match read {
            Ok(signed) => {
                let m = &signed.mark;
                AgentLog::info(&format!("update check: {} is marked urgent since {} ({})", m.version, m.emergency_since, m.class));
                Some(signed)
            }
            Err(e) => {
                AgentLog::warn(&format!("update check: the urgent mark is ignored: {e}"));
                None
            }
        }
    }

    fn run_feed_check(
        &self,
        cfg: &EffectiveConfig,
        now: DateTime<Utc>,
        ct: &CancelToken,
    ) -> CheckOutcome {
        let Ok(running) = Version::parse(&cfg.current_version) else {
            return CheckOutcome::Rejected("Invalid installed version.".to_string());
        };
        let allow_prerelease = !running.pre.is_empty();
        let ua = format!("BetterRecall-Updater/{}", cfg.current_version);
        let feed_headers = [
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
            ("User-Agent", ua.as_str()),
        ];
        let asset_headers = [("User-Agent", ua.as_str())];

        let cancel = || ct.is_cancelled();
        let dl = make_downloader(cfg.fast_retries);

        let now_sys = system_time_from_utc(now);
        let sig_name = cfg
            .trust_root
            .as_ref()
            .map_or(UPDATE_SIG_JSON, |r| r.update_sig_asset());
        let verified_trust = match cfg.trust_root.as_ref() {
            Some(v1) => match self.fetch_trust_chain(cfg, v1, &dl, &asset_headers, now_sys, &cancel) {
                Ok(t) => Some(t),
                Err(TrustFetchErr::Cancelled) => return CheckOutcome::Cancelled,
                Err(TrustFetchErr::InvalidRoot(reason)) => {
                    return CheckOutcome::Rejected(format!("Trust root verification failed: {reason}"));
                }
            },
            None => None,
        };

        let feed_bytes = match dl.get_bytes_cancellable(
            &cfg.feed_url,
            MAX_FEED_BYTES,
            &feed_headers,
            &cancel,
        ) {
            Ok(b) => b,
            Err(FetchError::Cancelled) => return CheckOutcome::Cancelled,
            Err(FetchError::Offline) => return CheckOutcome::Offline,
            Err(FetchError::Http {
                status: 403 | 429, ..
            }) => return CheckOutcome::Rejected(RATE_LIMIT_ERROR.to_string()),
            Err(e) => return CheckOutcome::Rejected(sanitize_fetch_error(&e)),
        };

        let releases: Vec<GhRelease> = match serde_json::from_slice(&feed_bytes) {
            Ok(r) => r,
            Err(_) => {
                return CheckOutcome::Rejected("Release feed could not be parsed.".to_string());
            }
        };

        let mut best: Option<(Version, &GhRelease)> = None;
        for rel in &releases {
            if rel.draft {
                continue;
            }
            if rel.prerelease && !allow_prerelease {
                continue;
            }
            let raw_tag = rel
                .tag_name
                .strip_prefix('v')
                .unwrap_or(&rel.tag_name);
            let Ok(ver) = Version::parse(raw_tag) else {
                continue;
            };
            if !allow_prerelease && !ver.pre.is_empty() {
                continue;
            }
            let has_manifest = rel.assets.iter().any(|a| a.name == UPDATE_JSON);
            let has_sig = rel.assets.iter().any(|a| a.name == sig_name);
            if !has_manifest || !has_sig {
                continue;
            }
            if best.as_ref().is_none_or(|(b, _)| ver > *b) {
                best = Some((ver, rel));
            }
        }

        let Some((tag_ver, rel)) = best else {
            return CheckOutcome::NoRelease;
        };

        let notes_url = rel
            .html_url
            .as_deref()
            .filter(|u| u.starts_with(&cfg.allowed_prefix))
            .map(str::to_string);
        let published_at = rel
            .published_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc));

        let Some(ref trust) = verified_trust else {
            return CheckOutcome::Unverifiable {
                version: tag_ver,
                notes_url,
                published_at,
            };
        };

        let Some(manifest_asset) = rel.assets.iter().find(|a| a.name == UPDATE_JSON) else {
            return CheckOutcome::Rejected("Release is missing update.json.".to_string());
        };
        let Some(sig_asset) = rel.assets.iter().find(|a| a.name == sig_name) else {
            return CheckOutcome::Rejected(format!("Release is missing {sig_name}."));
        };

        if !manifest_asset
            .browser_download_url
            .starts_with(&cfg.allowed_prefix)
            || !sig_asset
                .browser_download_url
                .starts_with(&cfg.allowed_prefix)
        {
            return CheckOutcome::Rejected(
                "Release asset URL is outside the allowed release host.".to_string(),
            );
        }

        let manifest_bytes = match dl.get_bytes_cancellable(
            &manifest_asset.browser_download_url,
            MAX_MANIFEST_BYTES,
            &asset_headers,
            &cancel,
        ) {
            Ok(b) => b,
            Err(FetchError::Cancelled) => return CheckOutcome::Cancelled,
            Err(FetchError::Offline) => return CheckOutcome::Offline,
            Err(FetchError::Http {
                status: 403 | 429, ..
            }) => return CheckOutcome::Rejected(RATE_LIMIT_ERROR.to_string()),
            Err(e) => return CheckOutcome::Rejected(sanitize_fetch_error(&e)),
        };
        let sig_bytes = match dl.get_bytes_cancellable(
            &sig_asset.browser_download_url,
            MAX_SIG_BYTES,
            &asset_headers,
            &cancel,
        ) {
            Ok(b) => b,
            Err(FetchError::Cancelled) => return CheckOutcome::Cancelled,
            Err(FetchError::Offline) => return CheckOutcome::Offline,
            Err(FetchError::Http {
                status: 403 | 429, ..
            }) => return CheckOutcome::Rejected(RATE_LIMIT_ERROR.to_string()),
            Err(e) => return CheckOutcome::Rejected(sanitize_fetch_error(&e)),
        };

        let channel = release_channel(&tag_ver);
        let (manifest, signed_by) =
            match verify_update_manifest(&manifest_bytes, &sig_bytes, trust, channel) {
                Ok(pair) => pair,
                Err(e) => {
                    return CheckOutcome::Rejected(format!("Update signature check failed: {e}"));
                }
            };

        let Ok(manifest_ver) = Version::parse(&manifest.version) else {
            return CheckOutcome::Rejected("Update manifest version is not valid semver.".to_string());
        };
        if manifest_ver != tag_ver {
            return CheckOutcome::Rejected(
                "Update manifest version does not match the release tag.".to_string(),
            );
        }
        if !is_valid_installer_name(&manifest.installer) {
            return CheckOutcome::Rejected(
                "Update manifest installer filename is invalid.".to_string(),
            );
        }
        if manifest.size > MAX_INSTALLER_BYTES {
            return CheckOutcome::Rejected(
                "Update installer exceeds the 4 GiB size limit.".to_string(),
            );
        }

        let Some(installer_asset) = rel.assets.iter().find(|a| a.name == manifest.installer) else {
            return CheckOutcome::Rejected(
                "Release does not contain the installer named in the manifest.".to_string(),
            );
        };
        if installer_asset.size != manifest.size {
            return CheckOutcome::Rejected(
                "Installer asset size does not match the signed manifest.".to_string(),
            );
        }
        if !installer_asset
            .browser_download_url
            .starts_with(&cfg.allowed_prefix)
        {
            return CheckOutcome::Rejected(
                "Installer download URL is outside the allowed release host.".to_string(),
            );
        }

        let emergency = (tag_ver > running && same_line(&tag_ver, &running))
            .then(|| self.fetch_emergency(cfg, rel, &manifest_bytes, trust, channel, &dl, &asset_headers, &cancel))
            .flatten();
        if ct.is_cancelled() {
            return CheckOutcome::Cancelled;
        }

        CheckOutcome::Verified(Box::new(VerifiedRelease {
            emergency,
            version: manifest_ver,
            notes_url,
            published_at,
            manifest,
            manifest_bytes,
            sig_bytes,
            installer_url: installer_asset.browser_download_url.clone(),
            signed_by: signed_by.owner,
        }))
    }
}

fn wait_for_exit(process: &ProcessHandle) -> Option<u32> {
    // SAFETY: `process` owns a valid Win32 process handle that stays open for the whole call.
    if unsafe { WaitForSingleObject(process.0, INFINITE) } != WAIT_OBJECT_0 {
        return None;
    }
    let mut exit_code = 0u32;
    // SAFETY: `process` owns a valid process handle and exit_code is a valid writable stack u32.
    unsafe { GetExitCodeProcess(process.0, &mut exit_code) }.is_ok().then_some(exit_code)
}

fn watch_installer(process: &ProcessHandle, runtime: &Mutex<RuntimeState>, fence: &SetupFence, home: &Path, version: &str, running: &str) {
    let exit_code = wait_for_exit(process);
    let waited = Instant::now();
    while waited.elapsed() < crate::SETUP_WAIT_MAX && fence.is_setup_closing() {
        std::thread::sleep(SETUP_POLL);
    }
    let is_busy = fence.is_setup_closing();
    let mut rt = runtime.lock().unwrap_or_else(|e| e.into_inner());
    rt.is_watched = false;
    let Some(exit_code) = exit_code.filter(|_| !is_busy) else {
        AgentLog::warn(&format!("the result of the installer for {version} is not known yet"));
        return;
    };
    let is_new = |r: &LastInstallReport| rt.persisted.last_install_handled_utc.as_deref() != Some(&r.utc);
    if let Some(report) = read_install_report(home).filter(|r| r.version == version && is_new(r)) {
        rt.persisted.last_install_handled_utc = Some(report.utc);
    } else {
        rt.persisted.counted_without_report = Some(version.to_string());
    }
    let error = if exit_code == 0 {
        AgentLog::warn(&format!("installer exited with code 0 for {version}, but version {running} is still running"));
        unchanged_text(version, running)
    } else {
        AgentLog::warn(&format!("installer exited with code {exit_code} for {version}"));
        format!("Update could not be installed (setup exit code {exit_code}).")
    };
    rt.persisted.note_not_installed(version, running, &error, Utc::now());
    rt.settle("error", Some(error));
    rt.install_error = true;
    rt.persisted.install_started = None;
    rt.persisted.record_failure(version, Utc::now());
    let _ = save_state(&updates_state_path(home), &rt.persisted);
}

enum TrustFetchErr {
    Cancelled,
    InvalidRoot(String),
}

fn system_time_from_utc(dt: DateTime<Utc>) -> SystemTime {
    let secs = dt.timestamp();
    if secs >= 0 {
        UNIX_EPOCH + Duration::from_secs(secs as u64)
    } else {
        UNIX_EPOCH
    }
}

fn release_channel(ver: &Version) -> &'static str {
    if !ver.pre.is_empty() { "dev" } else { "stable" }
}

fn is_trust_expiring_soon(expires_rfc3339: &str, now: SystemTime) -> bool {
    let Ok(exp) = parse_rfc3339_utc(expires_rfc3339) else {
        return false;
    };
    now >= exp
        || exp
            .duration_since(now)
            .is_ok_and(|rem| rem <= Duration::from_secs(TRUST_EXPIRY_WARN_DAYS * 86_400))
}

struct ApplyingGuard<'a> {
    runtime: &'a Mutex<RuntimeState>,
    prev_state: String,
    prev_error: Option<String>,
    prev_install_error: bool,
    armed: bool,
}

impl Drop for ApplyingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt.state = std::mem::take(&mut self.prev_state);
            rt.error = self.prev_error.take();
            rt.install_error = self.prev_install_error;
        }
    }
}

struct FlagGuard<'a> {
    flag: &'a AtomicBool,
}

impl Drop for FlagGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

struct UpdateProgressSink<'a> {
    emit: RefCell<&'a mut dyn FnMut(UpdateProgress)>,
    done: RefCell<u64>,
    actual: RefCell<u64>,
    received: Cell<u64>,
    total: RefCell<u64>,
    last_emit: RefCell<Option<Instant>>,
    phase: Cell<&'static str>,
    file_base: Cell<u64>,
}

impl<'a> UpdateProgressSink<'a> {
    fn new(emit: &'a mut dyn FnMut(UpdateProgress)) -> Self {
        Self {
            emit: RefCell::new(emit),
            done: RefCell::new(0),
            actual: RefCell::new(0),
            received: Cell::new(0),
            total: RefCell::new(0),
            last_emit: RefCell::new(None),
            phase: Cell::new("downloading"),
            file_base: Cell::new(0),
        }
    }

    fn start_models(&self, total: u64) {
        self.phase.set("models");
        self.init_progress(0, total);
        self.emit_now(UpdateProgress {
            phase: "models".to_string(),
            done_bytes: 0,
            total_bytes: total,
            error: None,
        });
    }

    fn init_progress(&self, done: u64, total: u64) {
        *self.done.borrow_mut() = done;
        *self.actual.borrow_mut() = done;
        *self.total.borrow_mut() = total;
    }

    fn emit_now(&self, p: UpdateProgress) {
        (self.emit.borrow_mut())(p);
        *self.last_emit.borrow_mut() = Some(Instant::now());
    }

    fn received(&self) -> u64 {
        self.received.get()
    }

    fn snapshot(&self) -> (u64, u64) {
        (*self.done.borrow(), *self.total.borrow())
    }
}

impl FetchProgress for UpdateProgressSink<'_> {
    fn total(&self, bytes: u64) {
        if bytes > 0 {
            *self.total.borrow_mut() = bytes;
        }
    }

    fn file(&self, _rel_path: &str) {
        self.file_base.set(*self.done.borrow());
    }

    fn position(&self, offset: u64) {
        let offset = self.file_base.get().saturating_add(offset);
        *self.actual.borrow_mut() = offset;
        let mut d = self.done.borrow_mut();
        *d = (*d).max(offset);
    }

    fn bytes(&self, delta: u64) {
        self.received.set(self.received.get().saturating_add(delta));
        let done = {
            let mut a = self.actual.borrow_mut();
            *a = a.saturating_add(delta);
            let mut d = self.done.borrow_mut();
            *d = (*d).max(*a);
            *d
        };
        let due = self
            .last_emit
            .borrow()
            .is_none_or(|t| t.elapsed() >= PROGRESS_MIN_INTERVAL);
        if due {
            let total = *self.total.borrow();
            self.emit_now(UpdateProgress {
                phase: self.phase.get().to_string(),
                done_bytes: done.min(total),
                total_bytes: total,
                error: None,
            });
        }
    }
}

fn make_downloader(fast_retries: bool) -> Downloader {
    if fast_retries {
        Downloader::new().with_retry_delays(vec![Duration::from_millis(10)])
    } else {
        Downloader::new()
    }
}

fn make_installer_downloader(fast_retries: bool) -> Downloader {
    let (delays, policy) = if fast_retries {
        (
            vec![Duration::from_millis(10); DOWNLOAD_RETRY_DELAYS_SECS.len()],
            StallPolicy {
                idle_timeout: TEST_DOWNLOAD_IDLE_TIMEOUT,
                min_rate: None,
                reset_retries_on_progress: true,
                max_body_time: Some(DOWNLOAD_MAX_BODY_TIME),
            },
        )
    } else {
        (
            DOWNLOAD_RETRY_DELAYS_SECS
                .iter()
                .map(|&s| Duration::from_secs(s))
                .collect(),
            StallPolicy {
                idle_timeout: DOWNLOAD_IDLE_TIMEOUT,
                min_rate: Some(DOWNLOAD_MIN_RATE),
                reset_retries_on_progress: true,
                max_body_time: Some(DOWNLOAD_MAX_BODY_TIME),
            },
        )
    };
    Downloader::new()
        .with_retry_delays(delays)
        .with_stall_policy(policy)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartMeta {
    version: String,
    url: String,
    size: u64,
    sha256: String,
}

impl PartMeta {
    fn same_installer(&self, other: &PartMeta) -> bool {
        self.version == other.version
            && self.size == other.size
            && self.sha256.eq_ignore_ascii_case(&other.sha256)
    }
}

fn part_meta_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part.json");
    PathBuf::from(os)
}

fn load_part_meta(path: &Path) -> Option<PartMeta> {
    let raw = fs::read(path).ok()?;
    if raw.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

fn save_part_meta(path: &Path, meta: &PartMeta) -> io::Result<()> {
    let bytes =
        serde_json::to_vec(meta).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    atomic_file::write(path, &bytes)
}

fn updates_state_path(home: &Path) -> PathBuf {
    DataPaths::updates_dir(home).join(STATE_FILE_NAME)
}

fn load_state(path: &Path) -> PersistedState {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(_) => PersistedState::default(),
    }
}

fn save_state(path: &Path, state: &PersistedState) -> io::Result<()> {
    let bytes = serde_json::to_vec(state)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    atomic_file::write(path, &bytes)
}

fn payload_is_gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
        || matches!(
            e.raw_os_error().map(|c| c as u32),
            Some(c) if c == ERROR_VIRUS_INFECTED.0 || c == ERROR_VIRUS_DELETED.0
        )
}

fn clean_other_version_dirs(updates_root: &Path, keep_version: &str) {
    let Ok(entries) = fs::read_dir(updates_root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.eq_ignore_ascii_case(keep_version)
            || name_str.eq_ignore_ascii_case("trust")
            || name_str.eq_ignore_ascii_case("trust-pq")
        {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

fn clean_old_version_dirs(updates_root: &Path, running: &Version) {
    let Ok(entries) = fs::read_dir(updates_root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir())
            && Version::parse(&entry.file_name().to_string_lossy()).is_ok_and(|v| v <= *running)
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn part_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn is_valid_installer_name(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('\0')
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
    {
        return false;
    }
    br_contracts::strip_suffix_ci(name, ".exe").is_some_and(|stem| !stem.is_empty())
}

fn hash_open_file(file: &mut File) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUF_LEN];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn ct_eq_str(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn sanitize_fetch_error(err: &FetchError) -> String {
    match err {
        FetchError::Http {
            status: 403 | 429, ..
        } => RATE_LIMIT_ERROR.to_string(),
        FetchError::Http { status, .. } => format!("Download failed (HTTP {status})."),
        FetchError::Verify { .. } => "Downloaded installer failed verification.".to_string(),
        FetchError::NotEnoughSpace { .. } => "Not enough free disk space.".to_string(),
        FetchError::Offline => OFFLINE_ERROR.to_string(),
        FetchError::Cancelled => "Download cancelled.".to_string(),
        FetchError::Io { .. } => "Transfer or disk error while downloading update.".to_string(),
        FetchError::Catalog(msg) => format!("Invalid update data: {msg}"),
        FetchError::InUse => "Another download is writing this file.".to_string(),
        FetchError::FileOpen { .. } => "A file of the download is in use.".to_string(),
    }
}

pub(crate) fn to_wide_nul(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

fn launch_installer_detached(installer_path: &Path, work_dir: &Path, args: &[String]) -> io::Result<HANDLE> {
    let app_w = to_wide_nul(&installer_path.to_string_lossy());
    let dir_w = to_wide_nul(&work_dir.to_string_lossy());
    let cmd_str = format!("\"{}\" {}", installer_path.display(), args.join(" "));

    let base_flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    let breakaway_flags = base_flags | CREATE_BREAKAWAY_FROM_JOB;

    match spawn_with_flags(&app_w, &cmd_str, &dir_w, breakaway_flags) {
        Ok(h) => Ok(h),
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) => {
            spawn_with_flags(&app_w, &cmd_str, &dir_w, base_flags)
        }
        Err(e) => Err(e),
    }
}

fn win32_code_from_hresult(hr: i32) -> i32 {
    let u = hr as u32;
    if u & 0xFFFF_0000 == 0x8007_0000 {
        (u & 0xFFFF) as i32
    } else {
        hr
    }
}

fn spawn_with_flags(
    app_w: &[u16],
    cmd_str: &str,
    dir_w: &[u16],
    flags: PROCESS_CREATION_FLAGS,
) -> io::Result<HANDLE> {
    let pi = create_process(app_w, cmd_str, dir_w, flags)?;
    // SAFETY: pi.hThread is an owned thread handle closed once here; the caller owns pi.hProcess.
    unsafe {
        let _ = CloseHandle(pi.hThread);
    }
    Ok(pi.hProcess)
}

pub(crate) fn create_process(
    app_w: &[u16],
    cmd_str: &str,
    dir_w: &[u16],
    flags: PROCESS_CREATION_FLAGS,
) -> io::Result<PROCESS_INFORMATION> {
    let mut cmd_w = to_wide_nul(cmd_str);
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: app_w, dir_w, and mutable cmd_w are NUL-terminated UTF-16 buffers alive for CreateProcessW; si.cb is set, no handle is inherited, and the caller owns both handles in pi.
    unsafe {
        CreateProcessW(
            PCWSTR(app_w.as_ptr()),
            Some(PWSTR(cmd_w.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            PCWSTR(dir_w.as_ptr()),
            &si,
            &mut pi,
        )
        .map_err(|e| io::Error::from_raw_os_error(win32_code_from_hresult(e.code().0)))?;
    }
    Ok(pi)
}
