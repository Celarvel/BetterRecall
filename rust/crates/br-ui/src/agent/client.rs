// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Line-protocol pipe client (`AgentClient.cs`, `OneShotClient`, `OwnConnection`, `AgentResult.cs`,
//! `ServerTrust.cs`, and `AgentApi.cs` verb wrappers).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use br_contracts as c;
use br_contracts::gate_names::gate_rule_wire;
use br_contracts::{Envelope, InstallLayout, LineError, LineProtocol};
use br_core::{CancelToken, PipeClient, PipeConnectResult};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::agent::convert;
use crate::mock::{AgentError, AgentErrorKind, AgentErrors, types as ui};

const READ_ONLY_VERBS: &[&str] = &[
    "version", "status", "search", "get", "thumb", "keyframe", "info", "timeline", "facets", "audit",
];

const READ_ONLY_LINES: &[&str] = &[
    "history",
    "password",
    "ai",
    "settings get",
    "replay list",
    "bench last",
    "chat list",
    "models list",
    "update status",
];

pub type ClassifiedCallback = Arc<dyn Fn(AgentErrorKind) + Send + Sync>;

#[derive(Debug, Clone)]
pub enum PipeTrust {
    InstalledAgent(PathBuf),
    #[cfg(test)]
    OwnProcess,
}

impl PipeTrust {
    pub fn installed_agent_path(ui_base_dir: &Path) -> PathBuf {
        let trimmed = ui_base_dir
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        let ui_dir = PathBuf::from(trimmed);
        let install_dir = ui_dir.parent().unwrap_or(&ui_dir);
        InstallLayout::full(install_dir, InstallLayout::AGENT_EXE)
    }

    pub fn connect(
        &self,
        pipe_name: &str,
        timeout_ms: u32,
        ct: &CancelToken,
    ) -> Result<PipeClient, AgentErrorKind> {
        let expected = match self {
            Self::InstalledAgent(expected) => expected.clone(),
            #[cfg(test)]
            Self::OwnProcess => std::env::current_exe().unwrap_or_default(),
        };
        let expected_str = expected.to_string_lossy();
        let timeout_ms = if agent_recently_absent() { 0 } else { timeout_ms };
        // PRIVACY: refuse any UI pipe connection whose server executable does not match the installed agent.
        let (res, client) = PipeClient::connect(pipe_name, &expected_str, timeout_ms, ct);
        match (res, client) {
            (PipeConnectResult::Ok, Some(c)) => {
                LAST_ABSENT_MS.store(0, Ordering::Release);
                Ok(c)
            }
            (PipeConnectResult::NotTrusted, _) => Err(AgentErrorKind::NotTrusted),
            _ if !ct.is_cancelled() && PipeClient::server_listening(pipe_name) => {
                Err(AgentErrorKind::Busy)
            }
            _ => {
                if timeout_ms > 0 && !ct.is_cancelled() {
                    LAST_ABSENT_MS.store(process_ms().max(1), Ordering::Release);
                }
                Err(AgentErrorKind::NotRunning)
            }
        }
    }
}

static LAST_ABSENT_MS: AtomicU64 = AtomicU64::new(0);
const ABSENT_FAST_FAIL_MS: u64 = 3000;

fn process_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn agent_recently_absent() -> bool {
    let t = LAST_ABSENT_MS.load(Ordering::Acquire);
    t != 0 && process_ms().saturating_sub(t) < ABSENT_FAST_FAIL_MS
}

#[derive(Debug, Clone)]
pub struct RawAgentResult {
    pub ok: bool,
    pub data: Value,
    pub kind: AgentErrorKind,
    pub error: Option<String>,
}

impl RawAgentResult {
    pub fn success(data: Value) -> Self {
        Self {
            ok: true,
            data,
            kind: AgentErrorKind::None,
            error: None,
        }
    }

    pub fn fail(kind: AgentErrorKind, error: Option<String>) -> Self {
        Self {
            ok: false,
            data: Value::Null,
            kind,
            error,
        }
    }

    pub fn is_locked(&self) -> bool {
        self.kind == AgentErrorKind::Locked
    }

    pub fn from_envelope(ok: bool, data: Option<Value>, error: Option<String>) -> Self {
        if ok {
            return Self::success(data.unwrap_or(Value::Null));
        }
        match error.as_deref() {
            Some(AgentErrors::STORE_LOCKED) => Self::fail(AgentErrorKind::Locked, error),
            Some(AgentErrors::STORE_NOT_OPEN) => Self::fail(AgentErrorKind::NotOpen, error),
            _ => Self::fail(
                AgentErrorKind::Server,
                Some(error.unwrap_or_else(|| AgentErrors::INTERNAL.to_string())),
            ),
        }
    }

    pub fn parse_line(response: &str) -> Self {
        match Envelope::parse(response) {
            Ok((ok, data, error)) => Self::from_envelope(ok, data, error),
            Err(_) => Self::fail(AgentErrorKind::Protocol, Some("Bad response.".to_string())),
        }
    }

    pub fn into_typed<T>(self, map: impl FnOnce(&Value) -> Result<T, ()>) -> Result<T, AgentError> {
        if !self.ok {
            return Err(AgentError::from_wire(self.kind, self.error.as_deref()));
        }
        map(&self.data)
            .map_err(|()| AgentError::from_wire(AgentErrorKind::Protocol, Some("Bad response.")))
    }

    pub fn into_unit(self) -> Result<(), AgentError> {
        if self.ok {
            Ok(())
        } else {
            Err(AgentError::from_wire(self.kind, self.error.as_deref()))
        }
    }
}

const MAIN_BUSY_WAIT: Duration = Duration::from_secs(2);

pub struct AgentClient {
    pipe_name: String,
    trust: PipeTrust,
    connect_timeout_ms: u32,
    conn: Mutex<Option<PipeClient>>,
    server_pid: AtomicI32,
    on_classified: Option<ClassifiedCallback>,
}

impl AgentClient {
    pub fn new(pipe_name: impl Into<String>, trust: PipeTrust) -> Self {
        Self::with_timeout(pipe_name, trust, 1000)
    }

    pub fn with_timeout(
        pipe_name: impl Into<String>,
        trust: PipeTrust,
        connect_timeout_ms: u32,
    ) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            trust,
            connect_timeout_ms,
            conn: Mutex::new(None),
            server_pid: AtomicI32::new(0),
            on_classified: None,
        }
    }

    pub fn with_classified_cb(mut self, cb: ClassifiedCallback) -> Self {
        self.on_classified = Some(cb);
        self
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub fn server_pid(&self) -> i32 {
        self.server_pid.load(Ordering::Acquire)
    }

    pub fn is_read_only(line: &str) -> bool {
        let verb = line.split(' ').next().unwrap_or(line);
        if READ_ONLY_VERBS.contains(&verb) {
            return true;
        }
        if READ_ONLY_LINES.contains(&line) {
            return true;
        }
        line.starts_with("chat get ")
    }

    pub fn is_session_bound(line: &str) -> bool {
        line.starts_with("purge ")
    }

    fn lock_unless_busy(&self, ct: &CancelToken) -> Option<MutexGuard<'_, Option<PipeClient>>> {
        let start = Instant::now();
        loop {
            match self.conn.try_lock() {
                Ok(g) => return Some(g),
                Err(TryLockError::Poisoned(p)) => return Some(p.into_inner()),
                Err(TryLockError::WouldBlock) => {}
            }
            if start.elapsed() >= MAIN_BUSY_WAIT || ct.is_cancelled() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn send(&self, line: &str, ct: &CancelToken) -> RawAgentResult {
        let result = self.send_unclassified(line, ct);
        if let Some(cb) = &self.on_classified {
            cb(result.kind);
        }
        result
    }

    pub(crate) fn send_unclassified(&self, line: &str, ct: &CancelToken) -> RawAgentResult {
        if line.len() > LineProtocol::MAX_UI_REQUEST_BYTES {
            return RawAgentResult::fail(
                AgentErrorKind::Server,
                Some(LineProtocol::TOO_LONG_UI_ERROR.to_string()),
            );
        }

        // LOCK: one request/reply at a time per pipe handle; a line that waits 2 s for it goes over its own connection, except purge lines (their token is per session).
        let mut guard = match self.lock_unless_busy(ct) {
            Some(g) => g,
            None if Self::is_session_bound(line) => {
                self.conn.lock().unwrap_or_else(|e| e.into_inner())
            }
            None => {
                if ct.is_cancelled() {
                    return RawAgentResult::fail(AgentErrorKind::NotRunning, None);
                }
                let mut side = None;
                let result = self.send_once(&mut side, line, ct).0;
                Self::drop_conn(&mut side);
                return result;
            }
        };
        let reused = guard.is_some();
        let (result, retry) = self.send_once(&mut guard, line, ct);
        if !retry || !reused || ct.is_cancelled() {
            return result;
        }
        self.send_once(&mut guard, line, ct).0
    }

    fn send_once(
        &self,
        guard: &mut Option<PipeClient>,
        line: &str,
        ct: &CancelToken,
    ) -> (RawAgentResult, bool) {
        if guard.is_none() {
            match self
                .trust
                .connect(&self.pipe_name, self.connect_timeout_ms, ct)
            {
                Ok(c) => {
                    self.server_pid.store(c.server_pid(), Ordering::Release);
                    *guard = Some(c);
                }
                Err(kind) => return (RawAgentResult::fail(kind, None), false),
            }
        }

        let Some(conn) = guard.as_mut() else {
            return (
                RawAgentResult::fail(AgentErrorKind::NotRunning, None),
                false,
            );
        };

        if let Err(err) = conn.write_line(line, ct) {
            Self::drop_conn(guard);
            if ct.is_cancelled() {
                return (
                    RawAgentResult::fail(AgentErrorKind::NotRunning, None),
                    false,
                );
            }
            return match err {
                LineError::TooLong(_) => (
                    RawAgentResult::fail(
                        AgentErrorKind::Server,
                        Some(LineProtocol::TOO_LONG_UI_ERROR.to_string()),
                    ),
                    false,
                ),
                LineError::Io(_) => (
                    RawAgentResult::fail(AgentErrorKind::NotRunning, None),
                    true,
                ),
            };
        }

        match conn.read_line(ct) {
            Ok(Some(resp)) => (RawAgentResult::parse_line(&resp), false),
            Ok(None) => {
                Self::drop_conn(guard);
                (
                    RawAgentResult::fail(AgentErrorKind::NotRunning, None),
                    Self::is_read_only(line),
                )
            }
            Err(_) => {
                Self::drop_conn(guard);
                if ct.is_cancelled() {
                    return (
                        RawAgentResult::fail(AgentErrorKind::NotRunning, None),
                        false,
                    );
                }
                (
                    RawAgentResult::fail(AgentErrorKind::NotRunning, None),
                    Self::is_read_only(line),
                )
            }
        }
    }

    pub fn stream(
        &self,
        line: &str,
        ct: &CancelToken,
        mut on_line: impl FnMut(&RawAgentResult) -> bool,
    ) -> RawAgentResult {
        if line.len() > LineProtocol::MAX_UI_REQUEST_BYTES {
            let r = RawAgentResult::fail(
                AgentErrorKind::Server,
                Some(LineProtocol::TOO_LONG_UI_ERROR.to_string()),
            );
            if let Some(cb) = &self.on_classified {
                cb(r.kind);
            }
            return r;
        }

        let result = {
            let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let reused = guard.is_some();
            if guard.is_none() {
                match self
                    .trust
                    .connect(&self.pipe_name, self.connect_timeout_ms, ct)
                {
                    Ok(c) => {
                        self.server_pid.store(c.server_pid(), Ordering::Release);
                        *guard = Some(c);
                    }
                    Err(kind) => {
                        let r = RawAgentResult::fail(kind, None);
                        drop(guard);
                        if let Some(cb) = &self.on_classified {
                            cb(r.kind);
                        }
                        return r;
                    }
                }
            }

            let write_res = guard.as_mut().unwrap().write_line(line, ct);
            if let Err(LineError::Io(_)) = write_res
                && reused
                && !ct.is_cancelled()
            {
                Self::drop_conn(&mut guard);
                match self
                    .trust
                    .connect(&self.pipe_name, self.connect_timeout_ms, ct)
                {
                    Ok(c) => {
                        self.server_pid.store(c.server_pid(), Ordering::Release);
                        *guard = Some(c);
                        if guard.as_mut().unwrap().write_line(line, ct).is_err() {
                            Self::drop_conn(&mut guard);
                            let r = RawAgentResult::fail(AgentErrorKind::NotRunning, None);
                            drop(guard);
                            if let Some(cb) = &self.on_classified {
                                cb(r.kind);
                            }
                            return r;
                        }
                    }
                    Err(kind) => {
                        let r = RawAgentResult::fail(kind, None);
                        drop(guard);
                        if let Some(cb) = &self.on_classified {
                            cb(r.kind);
                        }
                        return r;
                    }
                }
            } else if write_res.is_err() {
                Self::drop_conn(&mut guard);
                let r = RawAgentResult::fail(AgentErrorKind::NotRunning, None);
                drop(guard);
                if let Some(cb) = &self.on_classified {
                    cb(r.kind);
                }
                return r;
            }

            loop {
                match guard.as_mut().unwrap().read_line(ct) {
                    Ok(Some(resp)) => {
                        let parsed = RawAgentResult::parse_line(&resp);
                        let done = !parsed.ok || on_line(&parsed);
                        if done {
                            break parsed;
                        }
                    }
                    Ok(None) | Err(_) => {
                        Self::drop_conn(&mut guard);
                        break RawAgentResult::fail(AgentErrorKind::NotRunning, None);
                    }
                }
            }
        };

        if let Some(cb) = &self.on_classified {
            cb(result.kind);
        }
        result
    }

    pub fn close(&self) {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Self::drop_conn(&mut guard);
    }

    fn drop_conn(guard: &mut Option<PipeClient>) {
        if let Some(c) = guard.take() {
            c.close();
        }
    }
}

pub struct OneShotClient {
    create: Box<dyn Fn() -> AgentClient + Send + Sync>,
    fallback: Option<Arc<AgentClient>>,
    server_pid: AtomicI32,
    on_classified: Option<ClassifiedCallback>,
}

impl OneShotClient {
    pub fn new(
        create: impl Fn() -> AgentClient + Send + Sync + 'static,
        fallback: Option<Arc<AgentClient>>,
    ) -> Self {
        Self {
            create: Box::new(create),
            fallback,
            server_pid: AtomicI32::new(0),
            on_classified: None,
        }
    }

    pub fn with_classified_cb(mut self, cb: ClassifiedCallback) -> Self {
        self.on_classified = Some(cb);
        self
    }

    pub fn server_pid(&self) -> i32 {
        self.server_pid.load(Ordering::Acquire)
    }

    pub fn send(&self, line: &str, ct: &CancelToken) -> RawAgentResult {
        let c = (self.create)();
        let r = c.send_unclassified(line, ct);
        let pid = c.server_pid();
        if pid > 0 {
            self.server_pid.store(pid, Ordering::Release);
        }
        c.close();

        if r.kind == AgentErrorKind::NotRunning {
            if let Some(fb) = &self.fallback
                && AgentClient::is_read_only(line)
            {
                let r = fb.send(line, ct);
                let pid = fb.server_pid();
                if pid > 0 {
                    self.server_pid.store(pid, Ordering::Release);
                }
                return r;
            }
            return r;
        }

        if let Some(cb) = &self.on_classified {
            cb(r.kind);
        }
        r
    }
}

pub trait LineSender: Send + Sync {
    fn send(&self, line: &str, ct: &CancelToken) -> RawAgentResult;
}

impl LineSender for AgentClient {
    fn send(&self, line: &str, ct: &CancelToken) -> RawAgentResult {
        AgentClient::send(self, line, ct)
    }
}

impl LineSender for OneShotClient {
    fn send(&self, line: &str, ct: &CancelToken) -> RawAgentResult {
        OneShotClient::send(self, line, ct)
    }
}

pub struct WireAgentApi<'a, S: LineSender + ?Sized> {
    client: &'a S,
}

impl<'a, S: LineSender + ?Sized> WireAgentApi<'a, S> {
    pub fn new(client: &'a S) -> Self {
        Self { client }
    }

    pub fn version(&self, ct: &CancelToken) -> Result<c::VersionReply, AgentError> {
        self.client
            .send("version", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn status(&self, ct: &CancelToken) -> Result<ui::AgentStatus, AgentError> {
        self.client.send("status", ct).into_typed(|d| {
            let st: c::AgentStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_status(st))
        })
    }

    pub fn search(
        &self,
        q: &ui::SearchQuery,
        ct: &CancelToken,
    ) -> Result<ui::SearchResponse, AgentError> {
        let line = convert::build_search_line(q);
        self.client.send(&line, ct).into_typed(|d| {
            let resp: c::SearchResponse = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_search_response(resp))
        })
    }

    pub fn get(&self, id: &str, ct: &CancelToken) -> Result<ui::CaptureDetail, AgentError> {
        let line = format!("get {id}");
        self.client.send(&line, ct).into_typed(|d| {
            let det: c::CaptureDetail = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_capture_detail(det))
        })
    }

    pub fn thumb(
        &self,
        id: &str,
        width: i32,
        ct: &CancelToken,
    ) -> Result<c::ThumbData, AgentError> {
        let line = format!("thumb {id} {}", width.clamp(64, 1280));
        self.client
            .send(&line, ct)
            .into_typed(convert::parse_thumb_data)
    }

    pub fn keyframe(&self, id: &str, ct: &CancelToken) -> Result<c::ThumbData, AgentError> {
        let line = format!("keyframe {id}");
        self.client
            .send(&line, ct)
            .into_typed(convert::parse_thumb_data)
    }

    pub fn timeline(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: Option<usize>,
        ct: &CancelToken,
    ) -> Result<Vec<ui::CaptureMeta>, AgentError> {
        let mut line = format!(
            "timeline {} {}",
            convert::iso_utc(from),
            convert::iso_utc(to)
        );
        if let Some(l) = limit {
            line.push(' ');
            line.push_str(&l.clamp(1, 5000).to_string());
        }
        self.client.send(&line, ct).into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            let r: c::ItemsReply<c::CaptureMeta> =
                serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(r.items
                .into_iter()
                .map(convert::to_ui_capture_meta)
                .collect())
        })
    }

    pub fn unlock(
        &self,
        passphrase: Option<&str>,
        ct: &CancelToken,
    ) -> Result<c::UnlockReply, AgentError> {
        let line = match passphrase {
            Some(p) if !p.is_empty() => format!("unlock {p}"),
            _ => "unlock".to_string(),
        };
        self.client
            .send(&line, ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn lock(&self, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send("lock", ct).into_unit()
    }

    pub fn consent(&self, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send("consent", ct).into_unit()
    }

    pub fn pause(&self, seconds: Option<u32>, ct: &CancelToken) -> Result<(), AgentError> {
        let line = match seconds {
            Some(s) => format!("pause {s}"),
            None => "pause".to_string(),
        };
        self.client.send(&line, ct).into_unit()
    }

    pub fn resume(&self, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send("resume", ct).into_unit()
    }

    pub fn panic(&self, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send("panic", ct).into_unit()
    }

    pub fn settings_get(&self, ct: &CancelToken) -> Result<ui::Settings, AgentError> {
        self.client.send("settings get", ct).into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            convert::parse_settings(d).map_err(|_| ())
        })
    }

    pub fn settings_reset(&self, ct: &CancelToken) -> Result<ui::Settings, AgentError> {
        self.client.send("settings reset", ct).into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            convert::parse_settings(d).map_err(|_| ())
        })
    }

    pub fn settings_set(
        &self,
        partial: &Value,
        ct: &CancelToken,
    ) -> Result<ui::Settings, AgentError> {
        let line = format!(
            "settings set {}",
            serde_json::to_string(partial).unwrap_or_default()
        );
        self.client.send(&line, ct).into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            convert::parse_settings(d).map_err(|_| ())
        })
    }

    pub fn settings_effective(
        &self,
        ct: &CancelToken,
    ) -> Result<ui::EffectiveSettingsReply, AgentError> {
        self.client.send("settings effective", ct).into_typed(|d| {
            serde_json::from_value(d.clone()).map_err(|_| ())
        })
    }

    pub fn performance_estimate(
        &self,
        ct: &CancelToken,
    ) -> Result<ui::PerformanceEstimateReply, AgentError> {
        self.client
            .send("performance estimate", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn replay_save(&self, ct: &CancelToken) -> Result<ui::ReplayClip, AgentError> {
        self.client.send("replay save", ct).into_typed(|d| {
            let clip: c::ReplayClip = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_replay(clip))
        })
    }

    pub fn replay_list(&self, ct: &CancelToken) -> Result<Vec<ui::ReplayClip>, AgentError> {
        self.client.send("replay list", ct).into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            let r: c::ItemsReply<c::ReplayClip> =
                serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(r.items.into_iter().map(convert::to_ui_replay).collect())
        })
    }

    pub fn replay_export(&self, id: &str, path: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = format!("replay export {id} {path}");
        self.client.send(&line, ct).into_unit()
    }

    pub fn replay_delete(&self, id: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = format!("replay delete {id}");
        self.client.send(&line, ct).into_unit()
    }

    pub fn export(
        &self,
        req: &c::ExportRequest,
        ct: &CancelToken,
    ) -> Result<ui::ExportResult, AgentError> {
        let line = format!("export {}", serde_json::to_string(req).unwrap_or_default());
        self.client.send(&line, ct).into_typed(|d| {
            let res: c::ExportResult = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_export_result(res))
        })
    }

    pub fn purge_range(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        ct: &CancelToken,
    ) -> Result<ui::PurgeConfirmReply, AgentError> {
        let line = format!(
            "purge range {} {}",
            convert::iso_utc(from),
            convert::iso_utc(to)
        );
        self.client.send(&line, ct).into_typed(|d| {
            let r: c::PurgeConfirmReply = serde_json::from_value(d.clone()).map_err(|_| ())?;
            if r.confirm.is_empty() {
                return Err(());
            }
            Ok(convert::to_ui_purge_confirm(r))
        })
    }

    pub fn purge_app(
        &self,
        app: &str,
        ct: &CancelToken,
    ) -> Result<ui::PurgeConfirmReply, AgentError> {
        let line = format!("purge app {}", app.trim());
        self.client.send(&line, ct).into_typed(|d| {
            let r: c::PurgeConfirmReply = serde_json::from_value(d.clone()).map_err(|_| ())?;
            if r.confirm.is_empty() {
                return Err(());
            }
            Ok(convert::to_ui_purge_confirm(r))
        })
    }

    pub fn purge_id(
        &self,
        id: &str,
        ct: &CancelToken,
    ) -> Result<ui::PurgeConfirmReply, AgentError> {
        let line = format!("purge id {}", id.trim());
        self.client.send(&line, ct).into_typed(|d| {
            let r: c::PurgeConfirmReply = serde_json::from_value(d.clone()).map_err(|_| ())?;
            if r.confirm.is_empty() {
                return Err(());
            }
            Ok(convert::to_ui_purge_confirm(r))
        })
    }

    pub fn purge_site(
        &self,
        site: &str,
        ct: &CancelToken,
    ) -> Result<ui::PurgeConfirmReply, AgentError> {
        let line = format!("purge site {}", site.trim());
        self.client.send(&line, ct).into_typed(|d| {
            let r: c::PurgeConfirmReply = serde_json::from_value(d.clone()).map_err(|_| ())?;
            if r.confirm.is_empty() {
                return Err(());
            }
            Ok(convert::to_ui_purge_confirm(r))
        })
    }

    pub fn purge_all(&self, ct: &CancelToken) -> Result<ui::PurgeConfirmReply, AgentError> {
        self.purge_all_line("purge all", ct)
    }

    pub fn purge_all_typed(&self, ct: &CancelToken) -> Result<ui::PurgeConfirmReply, AgentError> {
        self.purge_all_line("purge all DELETE", ct)
    }

    fn purge_all_line(
        &self,
        line: &str,
        ct: &CancelToken,
    ) -> Result<ui::PurgeConfirmReply, AgentError> {
        self.client.send(line, ct).into_typed(|d| {
            let r: c::PurgeConfirmReply = serde_json::from_value(d.clone()).map_err(|_| ())?;
            if r.confirm.is_empty() {
                return Err(());
            }
            Ok(convert::to_ui_purge_confirm(r))
        })
    }

    pub fn purge_confirm(&self, token: &str, ct: &CancelToken) -> Result<usize, AgentError> {
        let line = format!("purge confirm {token}");
        self.client.send(&line, ct).into_typed(|d| {
            let n = d.get("purged").and_then(Value::as_i64).ok_or(())?;
            Ok(n.max(0) as usize)
        })
    }

    pub fn purge_confirm_result(
        &self,
        token: &str,
        ct: &CancelToken,
    ) -> Result<ui::PurgeAllResult, AgentError> {
        let line = format!("purge confirm {token}");
        self.client.send(&line, ct).into_typed(|d| {
            let r: c::PurgeResult = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_purge_all_result(r))
        })
    }

    pub fn facets(
        &self,
        from: Option<DateTime<Utc>>,
        to: Option<DateTime<Utc>>,
        ct: &CancelToken,
    ) -> Result<ui::FacetsReply, AgentError> {
        let line = match (from, to) {
            (Some(f), Some(t)) => {
                format!("facets {} {}", convert::iso_utc(f), convert::iso_utc(t))
            }
            _ => "facets".to_string(),
        };
        self.client.send(&line, ct).into_typed(|d| {
            let f: c::FacetsReply = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_facets(f))
        })
    }

    pub fn history(&self, ct: &CancelToken) -> Result<Vec<ui::HistoryEntry>, AgentError> {
        self.client.send("history", ct).into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            let r: c::ItemsReply<c::HistoryEntry> =
                serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_history(r.items))
        })
    }

    pub fn history_add(&self, q: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = format!("history add {}", convert::one_line(q));
        self.client.send(&line, ct).into_unit()
    }

    pub fn history_delete(&self, q: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = format!("history delete {}", convert::one_line(q));
        self.client.send(&line, ct).into_unit()
    }

    pub fn history_clear(&self, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send("history clear", ct).into_unit()
    }

    pub fn audit(
        &self,
        limit: Option<usize>,
        ct: &CancelToken,
    ) -> Result<Vec<ui::AuditEntry>, AgentError> {
        let line = match limit {
            Some(l) => format!("audit {l}"),
            None => "audit".to_string(),
        };
        self.client.send(&line, ct).into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            let r: c::ItemsReply<c::AuditEntry> =
                serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(r.items.into_iter().map(convert::to_ui_audit).collect())
        })
    }

    pub fn bench_last(&self, ct: &CancelToken) -> Result<Option<ui::BenchReport>, AgentError> {
        let raw = self.client.send("bench last", ct);
        if raw.kind == AgentErrorKind::Server && raw.error.as_deref() == Some(AgentErrors::NOT_FOUND) {
            return Ok(None);
        }
        raw.into_typed(|d| {
            let rep: c::BenchReport = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(Some(convert::to_ui_bench_report(rep)))
        })
    }

    pub fn bench_cancel(&self, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send("bench cancel", ct).into_unit()
    }

    pub fn bench_remember(&self, undo: &serde_json::Value, ct: &CancelToken) -> Result<(), AgentError> {
        let json = serde_json::to_string(undo).unwrap_or_else(|_| "{}".to_string());
        self.client.send(&format!("bench remember {json}"), ct).into_unit()
    }

    pub fn bench_undo(&self, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send("bench undo", ct).into_unit()
    }

    pub fn bench_full(&self, ct: &CancelToken) -> Result<ui::BenchReport, AgentError> {
        self.client.send("bench full", ct).into_typed(|d| {
            let rep: c::BenchReport = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_bench_report(rep))
        })
    }

    pub fn bench(&self, ct: &CancelToken) -> Result<ui::BenchResult, AgentError> {
        self.client.send("bench", ct).into_typed(|d| {
            let res: c::BenchResult = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_bench_result(res))
        })
    }

    pub fn password_status(&self, ct: &CancelToken) -> Result<ui::PasswordStatus, AgentError> {
        self.client.send("password", ct).into_typed(|d| {
            let ps: c::PasswordStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_password_status(ps))
        })
    }

    pub fn password_set(
        &self,
        current: Option<&str>,
        next: &str,
        ct: &CancelToken,
    ) -> Result<(), AgentError> {
        let line = format!(
            "password set {}",
            convert::password_json(current, Some(next))
        );
        self.client.send(&line, ct).into_unit()
    }

    pub fn password_setup(
        &self,
        next: &str,
        ct: &CancelToken,
    ) -> Result<c::UnlockReply, AgentError> {
        let line = format!("password setup {}", serde_json::json!({ "new": next }));
        self.client
            .send(&line, ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn password_reset(
        &self,
        code: Option<&str>,
        next: &str,
        ct: &CancelToken,
    ) -> Result<c::UnlockReply, AgentError> {
        let body = match code {
            Some(code) => serde_json::json!({ "code": code, "new": next }),
            None => serde_json::json!({ "new": next }),
        };
        self.client
            .send(&format!("password reset {body}"), ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn password_clear(&self, current: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = format!(
            "password clear {}",
            convert::password_json(Some(current), None)
        );
        self.client.send(&line, ct).into_unit()
    }

    pub fn verify_passphrase(&self, passphrase: &str, key_protection: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = convert::passphrase_verify_line(passphrase, key_protection);
        self.client.send(&line, ct).into_unit()
    }

    pub fn passphrase_rescue(&self, passphrase: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = format!(
            "passphrase rescue {}",
            serde_json::json!({ "passphrase": passphrase })
        );
        self.client.send(&line, ct).into_unit()
    }

    pub fn recovery_status(&self, ct: &CancelToken) -> Result<ui::RecoveryStatus, AgentError> {
        self.client.send("recovery", ct).into_typed(|d| {
            let r: c::RecoveryStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(ui::RecoveryStatus {
                set: r.set,
                retry_after_s: r.retry_after_s,
            })
        })
    }

    pub fn recovery_create(&self, ct: &CancelToken) -> Result<String, AgentError> {
        self.client.send("recovery create", ct).into_typed(|d| {
            let r: c::RecoveryCodeReply = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(r.code)
        })
    }

    pub fn recovery_remove(&self, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send("recovery remove", ct).into_unit()
    }

    pub fn recovery_unlock(&self, code: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = format!("recovery unlock {}", serde_json::json!({ "code": code }));
        self.client.send(&line, ct).into_unit()
    }

    pub fn os_integrity(
        &self,
        line: &str,
        ct: &CancelToken,
    ) -> Result<c::OsIntegrityState, AgentError> {
        self.client
            .send(line, ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn gate_list(&self, ct: &CancelToken) -> Result<ui::GateListReply, AgentError> {
        self.client
            .send("gate list", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn gate_toml(&self, sub: &str, ct: &CancelToken) -> Result<String, AgentError> {
        self.client.send(&format!("gate {sub}"), ct).into_typed(|d| {
            d.get("toml")
                .and_then(|v| v.as_str())
                .map(String::from)
                .ok_or(())
        })
    }

    pub fn gate_write(&self, sub: &str, toml: &str, base: Option<&str>, ct: &CancelToken) -> Result<(), AgentError> {
        let encoded = serde_json::to_string(toml)
            .map_err(|_| AgentError::server("Invalid TOML string."))?;
        if encoded.len() > ui::GATE_MAX_ENCODED_BYTES {
            return Err(AgentError::server(crate::i18n::tr(
                "This rules file is too large (limit 60 KB).",
            )));
        }
        let line = match base {
            Some(b) => format!("gate {sub} {{\"toml\":{encoded},\"base\":\"{b}\"}}"),
            None => format!("gate {sub} {encoded}"),
        };
        self.client.send(&line, ct).into_unit()
    }

    pub fn gate_run(&self, rule: &str, dry: bool, ct: &CancelToken) -> Result<u64, AgentError> {
        let sub = if dry { "dry-run" } else { "run" };
        let line = format!("gate {sub} {}", gate_rule_wire(rule));
        self.client.send(&line, ct).into_typed(|d| {
            d.get("runId")
                .and_then(|v| v.as_u64())
                .ok_or(())
        })
    }

    pub fn gate_unit(&self, line: &str, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send(line, ct).into_unit()
    }

    pub fn gate_history(
        &self,
        rule: &str,
        ct: &CancelToken,
    ) -> Result<Vec<ui::GateRunRecord>, AgentError> {
        let line = format!("gate history {}", gate_rule_wire(rule));
        self.client
            .send(&line, ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn gate_rejected(&self, ct: &CancelToken) -> Result<ui::GateRejectedReply, AgentError> {
        self.client
            .send("gate rejected", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn gate_callers(&self, ct: &CancelToken) -> Result<ui::GateCallersReply, AgentError> {
        self.client
            .send("gate callers", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn gate_edit_begin(&self, ct: &CancelToken) -> Result<ui::GateEditBeginReply, AgentError> {
        self.client
            .send("gate edit-begin", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn mcp_approvals(
        &self,
        line: &str,
        ct: &CancelToken,
    ) -> Result<Vec<crate::mock::types::McpStandingApproval>, AgentError> {
        self.client.send(line, ct).into_typed(|d| {
            serde_json::from_value(d.get("items").cloned().unwrap_or_default()).map_err(|_| ())
        })
    }

    pub fn pauses(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        ct: &CancelToken,
    ) -> Result<Vec<c::PauseSpan>, AgentError> {
        let line = format!("pauses {} {}", convert::iso_utc(from), convert::iso_utc(to));
        self.client
            .send(&line, ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn notice_dismiss(&self, code: &str, ct: &CancelToken) -> Result<(), AgentError> {
        self.client
            .send(&format!("notice dismiss {code}"), ct)
            .into_unit()
    }

    pub fn capture_recheck(&self, ct: &CancelToken) -> Result<c::CaptureRecheck, AgentError> {
        self.client
            .send("capture recheck", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn ocr_retry(&self, ct: &CancelToken) -> Result<c::OcrRetry, AgentError> {
        self.client
            .send("ocr retry", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn reindex_start(&self, ct: &CancelToken) -> Result<c::ReindexStatus, AgentError> {
        self.client
            .send("reindex start", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn embedding_switch_estimate(
        &self,
        family: &str,
        ct: &CancelToken,
    ) -> Result<c::EmbeddingSwitchEstimate, AgentError> {
        self.client
            .send(&format!("embedding-switch-estimate {family}"), ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn reindex_stop(&self, ct: &CancelToken) -> Result<c::ReindexStatus, AgentError> {
        self.client
            .send("reindex stop", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn ai_status(&self, ct: &CancelToken) -> Result<ui::AiStatus, AgentError> {
        self.client.send("ai", ct).into_typed(|d| {
            let ai: c::AiStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_ai_status(ai))
        })
    }

    pub fn ai_set_key(&self, key: &str, ct: &CancelToken) -> Result<ui::AiStatus, AgentError> {
        let line = format!("ai setkey {}", convert::one_line(key));
        self.client.send(&line, ct).into_typed(|d| {
            let ai: c::AiStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_ai_status(ai))
        })
    }

    fn integration_names(&self, line: &str, ct: &CancelToken) -> Result<Vec<String>, AgentError> {
        self.client.send(line, ct).into_typed(|d| {
            let names = d.get("names").and_then(|n| n.as_array()).ok_or(())?;
            Ok(names.iter().filter_map(|n| n.as_str().map(str::to_string)).collect())
        })
    }

    pub fn integration_secrets(&self, ct: &CancelToken) -> Result<Vec<String>, AgentError> {
        self.integration_names("integrations secrets", ct)
    }

    pub fn set_integration_secret(&self, name: &str, value: &str, ct: &CancelToken) -> Result<Vec<String>, AgentError> {
        let line = format!("integrations setsecret {} {}", convert::one_line(name), convert::one_line(value));
        self.integration_names(&line, ct)
    }

    pub fn clear_integration_secret(&self, name: &str, ct: &CancelToken) -> Result<Vec<String>, AgentError> {
        let line = format!("integrations clearsecret {}", convert::one_line(name));
        self.integration_names(&line, ct)
    }

    pub fn ai_probe(&self, target: &str, key: Option<&str>, ct: &CancelToken) -> Result<ui::LocalAiProbe, AgentError> {
        let mut line = format!("ai probe {}", convert::one_line(target.trim()));
        if let Some(k) = key.map(str::trim).filter(|k| !k.is_empty()) {
            line.push(' ');
            line.push_str(&convert::one_line(k));
        }
        self.client
            .send(&line, ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn ai_detect(&self, ct: &CancelToken) -> Result<Vec<ui::LocalAiFound>, AgentError> {
        self.client
            .send("ai detect", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn ai_ruleassist_preview(&self, req: &serde_json::Value, ct: &CancelToken) -> Result<ui::RuleAssistPreview, AgentError> {
        let line = format!("ai ruleassist-preview {req}");
        self.client
            .send(&line, ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn ai_ruleassist_send(&self, req: &serde_json::Value, ct: &CancelToken) -> Result<ui::RuleAssistAnswer, AgentError> {
        let line = format!("ai ruleassist-send {req}");
        self.client
            .send(&line, ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn ai_ruleassist_result(&self, name: &str, accepted: bool, ct: &CancelToken) -> Result<(), AgentError> {
        let line = format!("ai ruleassist-result {}", serde_json::json!({ "name": name, "accepted": accepted }));
        self.client.send(&line, ct).into_unit()
    }

    pub fn local_api_state(&self, ct: &CancelToken) -> Result<ui::LocalApiState, AgentError> {
        self.client
            .send("integrations localapi", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn local_api_new_token(&self, ct: &CancelToken) -> Result<ui::LocalApiState, AgentError> {
        self.client
            .send("integrations localapi-token", ct)
            .into_typed(|d| serde_json::from_value(d.clone()).map_err(|_| ()))
    }

    pub fn ai_clear_key(&self, ct: &CancelToken) -> Result<ui::AiStatus, AgentError> {
        self.client.send("ai clearkey", ct).into_typed(|d| {
            let ai: c::AiStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_ai_status(ai))
        })
    }

    pub fn describe_preview(
        &self,
        id: &str,
        ct: &CancelToken,
    ) -> Result<ui::DescribePreview, AgentError> {
        let line = format!("describe preview {id}");
        self.client.send(&line, ct).into_typed(|d| {
            let p: c::DescribePreview = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_describe_preview(p, id))
        })
    }

    pub fn describe_send(
        &self,
        token: &str,
        ct: &CancelToken,
    ) -> Result<ui::DescribeResult, AgentError> {
        let line = format!("describe send {token}");
        self.client.send(&line, ct).into_typed(|d| {
            let r: c::DescribeResult = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_describe_result(r))
        })
    }

    pub fn chat_list(&self, ct: &CancelToken) -> Result<Vec<ui::ChatSummary>, AgentError> {
        self.client.send("chat list", ct).into_typed(|d| {
            if !d.is_object() {
                return Err(());
            }
            let r: c::ItemsReply<c::ChatSummary> =
                serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(r.items
                .into_iter()
                .map(convert::to_ui_chat_summary)
                .collect())
        })
    }

    pub fn chat_get(&self, id: &str, ct: &CancelToken) -> Result<ui::ChatDetail, AgentError> {
        let line = format!("chat get {id}");
        self.client.send(&line, ct).into_typed(|d| {
            let det: c::ChatDetail = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_chat_detail(det))
        })
    }

    pub fn chat_rename(&self, id: &str, title: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = convert::chat_rename_line(id, title);
        self.client.send(&line, ct).into_unit()
    }

    pub fn chat_delete(&self, id: &str, ct: &CancelToken) -> Result<(), AgentError> {
        let line = format!("chat delete {id}");
        self.client.send(&line, ct).into_unit()
    }

    pub fn chat_clear(&self, ct: &CancelToken) -> Result<(), AgentError> {
        self.client.send("chat clear", ct).into_unit()
    }

    pub fn models_list(&self, ct: &CancelToken) -> Result<ui::ModelsList, AgentError> {
        self.client.send("models list", ct).into_typed(|d| {
            let m: c::ModelsList = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_models_list(m))
        })
    }

    pub fn update_status(&self, ct: &CancelToken) -> Result<ui::UpdateStatus, AgentError> {
        self.client.send("update status", ct).into_typed(|d| {
            let u: c::UpdateStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_update_status(u))
        })
    }

    pub fn update_check(&self, ct: &CancelToken) -> Result<ui::UpdateStatus, AgentError> {
        self.client.send("update check", ct).into_typed(|d| {
            let u: c::UpdateStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_update_status(u))
        })
    }

    pub fn update_apply(&self, ct: &CancelToken) -> Result<ui::UpdateStatus, AgentError> {
        self.client.send("update apply", ct).into_typed(|d| {
            let u: c::UpdateStatus = serde_json::from_value(d.clone()).map_err(|_| ())?;
            Ok(convert::to_ui_update_status(u))
        })
    }
}

pub fn chat_stream(
    run: &AgentClient,
    line: &str,
    ct: &CancelToken,
    mut on_event: impl FnMut(c::ChatEvent),
) -> Result<(), AgentError> {
    let r = run.stream(line, ct, |res| {
        let parsed: Result<c::ChatEvent, _> = serde_json::from_value(res.data.clone());
        match parsed {
            Ok(ev) => {
                let done = matches!(ev.event_type.as_str(), "done" | "approval" | "error");
                on_event(ev);
                done
            }
            Err(_) => {
                on_event(c::ChatEvent {
                    event_type: "error".to_string(),
                    chat_id: None,
                    text: Some(crate::i18n::tr("Bad response.").to_string()),
                    token: None,
                    query: None,
                    sources: None,
                    items: None,
                    share: None,
                    code: Some("protocol".to_string()),
                    retry_at: None,
                    usage: None,
                });
                true
            }
        }
    });
    r.into_unit()
}

pub fn models_download_stream(
    run: &AgentClient,
    target: &str,
    ct: &CancelToken,
    mut on_progress: impl FnMut(c::ModelsProgress),
) -> Result<(), AgentError> {
    let line = format!("models download {}", convert::one_line(target));
    let r = run.stream(&line, ct, |res| {
        let parsed: Result<c::ModelsProgress, _> = serde_json::from_value(res.data.clone());
        match parsed {
            Ok(p) => {
                let done = matches!(
                    p.phase.as_str(),
                    "done" | "cancelled" | "offline" | "failed"
                );
                on_progress(p);
                done
            }
            Err(_) => {
                on_progress(c::ModelsProgress {
                    phase: "failed".to_string(),
                    done_bytes: 0,
                    total_bytes: 0,
                    file: None,
                    error: Some(crate::i18n::tr("Bad response.").to_string()),
                });
                true
            }
        }
    });
    r.into_unit()
}

pub fn update_download_stream(
    run: &AgentClient,
    ct: &CancelToken,
    mut on_progress: impl FnMut(c::UpdateProgress),
) -> Result<(), AgentError> {
    let r = run.stream("update download", ct, |res| {
        let parsed: Result<c::UpdateProgress, _> = serde_json::from_value(res.data.clone());
        match parsed {
            Ok(p) => {
                let done = matches!(
                    p.phase.as_str(),
                    "done" | "cancelled" | "offline" | "failed"
                );
                on_progress(p);
                done
            }
            Err(_) => {
                on_progress(c::UpdateProgress {
                    phase: "failed".to_string(),
                    done_bytes: 0,
                    total_bytes: 0,
                    error: Some(crate::i18n::tr("Bad response.").to_string()),
                });
                true
            }
        }
    });
    r.into_unit()
}
