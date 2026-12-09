// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Host-side traits implemented by the agent (and test fakes) and consumed by `br-core`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use br_contracts::{
    AgentStatus, BenchReport, BenchResult, CaptureMeta, CaptureRecheck, ModelsList, ModelsProgress,
    OcrRetry, OsIntegrityState, ReindexStatus, ReplayClip, ThumbData, UpdateProgress, UpdateStatus,
};
use thiserror::Error;

use crate::cancel::{CancelToken, ListenerGuard};
use crate::crypto::HelloVerifyResult;

/// Errors returned by [`AgentControl`] operations.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error("Not found.")]
    NotFound,
    #[error("Store is locked.")]
    Locked,
    #[error("Operation cancelled.")]
    Cancelled,
    #[error("{0}")]
    InvalidOperation(String),
    #[error("Not supported.")]
    NotSupported,
    #[error("{0}")]
    Other(String),
}

/// Errors returned by [`QueryEmbedder::embed_query`].
#[derive(Debug, Error)]
pub enum EmbedError {
    #[error("Operation cancelled.")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

/// Agent state the command processor reads and changes (`IAgentControl`).
pub trait AgentControl: Send + Sync {
    fn get_status(&self) -> AgentStatus;
    fn pause(&self, duration: Option<Duration>, reason: &str);
    fn resume(&self, reason: &str);
    /// 0.4.5 `gpu yield` / `gpu release`: `Some(seconds)` asks BetterRecall to give the GPU to
    /// the caller `by`; `None` ends that request.
    fn gpu_request(&self, _seconds: Option<u64>, _by: &str) {}
    /// The UI side of the read gate (0.4.3: follows the foreground/background relock timers).
    fn is_unlocked(&self) -> bool;
    /// MCP and CLI pipes: open for `security.unlockTimeoutMin` after an unlock (0.4.3).
    fn is_unlocked_for_pipes(&self) -> bool {
        self.is_unlocked()
    }
    /// br-ui reports `foreground`, `background` or `activity` for its windows (0.4.3).
    fn ui_presence(&self, _presence: &str) {}
    /// 0.4.4: br-ui's window in front (`client_pid` is the UI's process), to own the next Windows
    /// Hello prompt so it opens above that window, even when the window is topmost.
    fn set_hello_owner(&self, _hwnd: isize, _client_pid: i32) {}
    /// 0.4.4 item 7: system, configuration and capture diagnostics for the log export.
    fn diag_report(&self) -> String {
        String::new()
    }
    /// 0.4.6 A4 (F7): the speech detector and this PC's Whisper model are installed. `settings set`
    /// refuses turning `audio.system`/`audio.mic` on while this is false.
    fn audio_models_ready(&self) -> bool {
        true
    }
    /// A long UI request (export, chat answer, search) starts (`true`) or ends (`false`).
    /// Sweep 12 Ac1: the UI side does not relock in the background while one runs.
    fn ui_busy(&self, _busy: bool) {}
    /// Lock, Panic or Win+L locked BetterRecall and no unlock has happened since. This holds
    /// for every pipe, even where `ipc.requireUnlocked` is off (sweep 12 Fc1).
    fn is_user_locked(&self) -> bool {
        false
    }
    fn unlock(&self, ct: &CancelToken) -> bool;
    fn unlock_detailed(&self, ct: &CancelToken) -> HelloVerifyResult {
        if self.unlock(ct) {
            HelloVerifyResult::Verified
        } else {
            HelloVerifyResult::Canceled
        }
    }
    /// Windows Hello check that opens nothing (unlock password reset). Default: not available.
    fn verify_user(&self, _ct: &CancelToken) -> HelloVerifyResult {
        HelloVerifyResult::DeviceNotPresent
    }
    /// Windows Hello check with a custom prompt message (e.g. `confirm-presence`).
    fn verify_user_message(&self, _message: &str, ct: &CancelToken) -> HelloVerifyResult {
        self.verify_user(ct)
    }
    /// Raises a Windows notification toast when privacy protection is lowered or restored.
    fn notify_privacy(&self, _title: &str, _body: &str) {}
    /// Dismisses the privacy-restored warning banner.
    fn dismiss_privacy_restored_notice(&self) {}
    fn lock(&self);
    fn consent(&self);
    fn save_replay(&self, ct: &CancelToken) -> Result<ReplayClip, AgentError>;
    fn list_replays(&self) -> Vec<ReplayClip>;
    fn export_replay(&self, id: &str, path: &Path, ct: &CancelToken) -> Result<(), AgentError>;
    fn delete_replay(&self, id: &str) -> Result<(), AgentError>;
    fn panic(&self);
    fn bench(&self, ct: &CancelToken) -> Result<BenchResult, AgentError>;

    fn bench_full(&self, _ct: &CancelToken) -> Result<BenchReport, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn models_list(&self) -> Result<ModelsList, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn models_download(
        &self,
        _target: &str,
        _emit: &mut dyn FnMut(ModelsProgress),
        _ct: &CancelToken,
    ) -> Result<(), AgentError> {
        Err(AgentError::NotSupported)
    }

    /// Deletes one downloaded (or partly downloaded) model component (0.4.3 Uninstall button).
    fn models_remove(&self, _id: &str) -> Result<ModelsList, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// Tries text recognition again now (0.4.3): clears the OCR failure state and restarts the
    /// worker when idle, unless the OCR model is not installed.
    fn ocr_retry(&self) -> Result<OcrRetry, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// 0.4.6 C3.B2: re-evaluates screenshot border consent and wakes waiting outputs.
    fn capture_recheck(&self) -> Result<CaptureRecheck, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// 0.4.5: starts background re-OCR and re-embedding of older captures.
    fn reindex_start(&self) -> Result<ReindexStatus, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// 0.4.5: stops background re-OCR and re-embedding and clears the persisted active flag.
    fn reindex_stop(&self) -> Result<ReindexStatus, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// 0.4.6 X3a: captures and estimated duration to switch to `family` (`betterrecall`, `siglip2`, `text`, `auto`).
    fn embedding_switch_estimate(
        &self,
        _family: &str,
    ) -> Result<br_contracts::EmbeddingSwitchEstimate, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn update_status(&self) -> Result<UpdateStatus, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn update_check(&self, _ct: &CancelToken) -> Result<UpdateStatus, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn update_download(
        &self,
        _emit: &mut dyn FnMut(UpdateProgress),
        _ct: &CancelToken,
    ) -> Result<(), AgentError> {
        Err(AgentError::NotSupported)
    }

    fn update_apply(&self) -> Result<UpdateStatus, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn open_read_gate(&self) {}

    /// Last OS Integrity report with ignore state (0.4.2 item 1).
    fn os_integrity_state(&self) -> Result<OsIntegrityState, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// Runs every OS Integrity check now (blocking) and returns the new state.
    fn os_integrity_run(&self, _ct: &CancelToken) -> Result<OsIntegrityState, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// Ignores (or stops ignoring) one finding value.
    fn os_integrity_ignore(
        &self,
        _check: &str,
        _fingerprint: &str,
        _ignore: bool,
    ) -> Result<OsIntegrityState, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// Ignores every finding of the last report.
    fn os_integrity_ignore_all(&self) -> Result<OsIntegrityState, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// Verified program behind the MCP server process `server_pid` (0.4.2 item 7.3).
    fn mcp_client(&self, _server_pid: i32) -> crate::ipc::mcp_gate::McpClientInfo {
        crate::ipc::mcp_gate::McpClientInfo::unknown()
    }

    /// A fresh capture of `app`'s window for MCP `capture_app_now`: refused for excluded apps and
    /// private windows. The caller redacts it.
    fn mcp_capture_app(&self, _app: &str, _ct: &CancelToken) -> Result<ThumbData, AgentError> {
        Err(AgentError::NotSupported)
    }

    /// Shows one MCP approval prompt and waits (at most 60 s) for the answer; no UI means Deny.
    /// `abandoned` turns true when no answer can be used any more (client gone, lock, tool off);
    /// the prompt then closes as Deny instead of waiting out its timeout.
    fn mcp_approve(
        &self,
        _req: &crate::ipc::mcp_gate::McpApprovalRequest,
        _abandoned: &dyn Fn() -> bool,
    ) -> crate::ipc::mcp_gate::McpApprovalAnswer {
        crate::ipc::mcp_gate::McpApprovalAnswer::Deny
    }

    /// Called after `recovery unlock` loads the data key into RAM so the agent can reopen the store.
    fn on_key_recovered(&self) {}

    /// Called after a key-protection rescue or notice dismissal changes agent warnings.
    fn on_warnings_changed(&self) {}

    fn on_panicked(&self, _cb: Arc<dyn Fn() + Send + Sync>) -> ListenerGuard {
        ListenerGuard::noop()
    }

    fn on_status_changed(
        &self,
        _cb: Arc<dyn Fn(&AgentStatus) + Send + Sync>,
    ) -> ListenerGuard {
        ListenerGuard::noop()
    }

    fn on_capture_stored(
        &self,
        _cb: Arc<dyn Fn(&CaptureMeta) + Send + Sync>,
    ) -> ListenerGuard {
        ListenerGuard::noop()
    }
}

/// Embeds a search query with the text tower (`IQueryEmbedder`).
pub trait QueryEmbedder: Send + Sync {
    fn embed_query(&self, text: &str, ct: &CancelToken) -> Result<Vec<f32>, EmbedError>;

    /// `false` while the worker is not running (cold start takes 10-15 s).
    fn warm(&self) -> bool {
        true
    }
}

/// On-demand preview from the stored keyframe, cached in RAM only (`IThumbnailer`).
pub trait Thumbnailer: Send + Sync {
    /// `width` 64..1280. WebP. `None` when the row or keyframe is gone.
    fn get_thumb(&self, id: &str, width: i32, ct: &CancelToken) -> Option<ThumbData>;
    fn clear_cache(&self);

    /// Stored keyframe to a format the reader can decode (`"ui"`, `"jpeg"`).
    fn transcode(&self, keyframe: ThumbData, _target: &str) -> ThumbData {
        keyframe
    }
}
