// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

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

#[derive(Debug, Error)]
pub enum EmbedError {
    #[error("Operation cancelled.")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateSource {
    Ui,
    Outside,
    Mcp,
}

impl GateSource {
    pub fn as_str(self) -> &'static str {
        match self {
            GateSource::Ui => "ui",
            GateSource::Outside => "outside",
            GateSource::Mcp => "mcp",
        }
    }
}

pub const ERR_GATE_PRESENCE: &str = "Confirm presence first.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateCall {
    List,
    Get,
    Export,
    Set { toml: String, base: Option<String>, presence_ok: bool },
    Import { toml: String, presence_ok: bool },
    Run { rule: String, dry: bool, source: GateSource, payload: Option<serde_json::Value>, caller: Option<String> },
    Enable { rule: String, on: bool, presence_ok: bool },
    WhileLocked { rule: String, on: bool },
    History { rule: String },
    OutsideList,
    OutsideHistory { rule: String },
    Emit { message: String, source: GateSource, payload: Option<serde_json::Value> },
    RuleMcp { rule: String },
    Rejected,
    AcceptRejected { name: String, presence_ok: bool },
    DiscardRejected { name: String },
    EditBegin,
    EditApply { nonce: String, presence_ok: bool },
    EditCancel { nonce: String },
    GetRule { rule: String },
    SetRule { toml: String, presence_ok: bool, dry: bool },
    DeleteRule { rule: String, presence_ok: bool, dry: bool },
    McpChange { rule: String, toml: Option<String>, marked: Option<String> },
}

pub trait AgentControl: Send + Sync {
    fn get_status(&self) -> AgentStatus;
    fn pause(&self, duration: Option<Duration>, reason: &str);
    fn resume(&self, reason: &str);
    fn is_panic_paused(&self) -> bool {
        false
    }
    fn gpu_request(&self, _seconds: Option<u64>, _by: &str) {}
    fn model_measurements(&self) -> Option<br_contracts::ModelMeasurements> {
        None
    }
    fn is_unlocked(&self) -> bool;
    fn is_unlocked_for_pipes(&self) -> bool {
        self.is_unlocked()
    }
    fn ui_presence(&self, _presence: &str) {}
    fn set_hello_owner(&self, _hwnd: isize, _client_pid: i32) {}
    fn note_ui_pid(&self, _pid: i32) {}
    fn ui_client_seen(&self, _pid: i32) {}
    fn diag_report(&self) -> String {
        String::new()
    }
    fn audio_models_ready(&self) -> bool {
        true
    }
    fn ui_busy(&self, _busy: bool) {}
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
    fn verify_user(&self, _ct: &CancelToken) -> HelloVerifyResult {
        HelloVerifyResult::DeviceNotPresent
    }
    fn verify_user_message(&self, _message: &str, ct: &CancelToken) -> HelloVerifyResult {
        self.verify_user(ct)
    }
    fn notify_privacy(&self, _title: &str, _body: &str) {}
    fn note_local_ai(&self, _failure_code: Option<&str>) {}
    fn dismiss_privacy_restored_notice(&self) {}

    fn dismiss_amd_notice(&self) {}

    fn dismiss_shortage(&self) {}

    fn forget_measurements(&self) -> Result<(), AgentError> {
        Err(AgentError::NotSupported)
    }

    fn retry_amd(&self) -> Result<(), AgentError> {
        Err(AgentError::NotSupported)
    }
    fn lock(&self);
    fn restart(&self) {}
    fn consent(&self);
    fn save_replay(&self, ct: &CancelToken) -> Result<ReplayClip, AgentError>;
    fn list_replays(&self) -> Vec<ReplayClip>;
    fn export_replay(&self, id: &str, path: &Path, ct: &CancelToken) -> Result<(), AgentError>;
    fn read_replay(&self, _id: &str, _offset: u64) -> Result<br_contracts::ReplayPart, AgentError> {
        Err(AgentError::NotFound)
    }
    fn delete_replay(&self, id: &str) -> Result<(), AgentError>;
    fn panic(&self);
    fn bench(&self, ct: &CancelToken) -> Result<BenchResult, AgentError>;

    fn bench_full(&self, _ct: &CancelToken) -> Result<BenchReport, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn bench_cancel(&self) {}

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

    fn models_remove(&self, _id: &str) -> Result<ModelsList, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn models_cancel(&self) -> Result<ModelsList, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn ocr_retry(&self) -> Result<OcrRetry, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn capture_recheck(&self) -> Result<CaptureRecheck, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn reindex_start(&self) -> Result<ReindexStatus, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn reindex_stop(&self) -> Result<ReindexStatus, AgentError> {
        Err(AgentError::NotSupported)
    }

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

    fn gate(&self, _call: GateCall) -> Result<String, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn open_read_gate(&self) {}

    fn read_gate_locks(&self) -> u64 {
        0
    }

    fn open_read_gate_since(&self, _locks: u64) -> bool {
        self.open_read_gate();
        true
    }

    fn os_integrity_state(&self) -> Result<OsIntegrityState, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn os_integrity_run(&self, _ct: &CancelToken) -> Result<OsIntegrityState, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn os_integrity_ignore(
        &self,
        _check: &str,
        _fingerprint: &str,
        _ignore: bool,
    ) -> Result<OsIntegrityState, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn os_integrity_ignore_all(&self) -> Result<OsIntegrityState, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn mcp_client(&self, _server_pid: i32) -> crate::ipc::mcp_gate::McpClientInfo {
        crate::ipc::mcp_gate::McpClientInfo::unknown()
    }

    fn process_created(&self, _pid: i32) -> Option<u64> {
        None
    }

    fn gate_caller(
        &self,
        _client_pid: i32,
        _created: Option<u64>,
        _image: &str,
    ) -> crate::ipc::gate_callers::OutsideCaller {
        crate::ipc::gate_callers::OutsideCaller::unknown()
    }

    fn gate_caller_prompt(&self, _id: &str, _display: &str, _script_host: bool) {}

    fn on_gate_event(&self, _cb: Arc<dyn Fn(&str) + Send + Sync>) -> ListenerGuard {
        ListenerGuard::noop()
    }

    fn mcp_capture_app(&self, _app: &str, _ct: &CancelToken) -> Result<ThumbData, AgentError> {
        Err(AgentError::NotSupported)
    }

    fn mcp_approve(
        &self,
        _req: &crate::ipc::mcp_gate::McpApprovalRequest,
        _abandoned: &dyn Fn() -> bool,
    ) -> crate::ipc::mcp_gate::McpApprovalReply {
        crate::ipc::mcp_gate::McpApprovalAnswer::Deny.into()
    }

    fn on_key_recovered(&self) {}

    fn open_store_now(&self) {}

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

pub trait QueryEmbedder: Send + Sync {
    fn embed_query(&self, text: &str, ct: &CancelToken) -> Result<Vec<f32>, EmbedError>;

    fn warm(&self) -> bool {
        true
    }

    fn embed_words(&self, _text: &str, _ct: &CancelToken) -> Option<Vec<f32>> {
        None
    }
}

pub trait Thumbnailer: Send + Sync {
    fn get_thumb(&self, id: &str, width: i32, ct: &CancelToken) -> Option<ThumbData>;
    fn clear_cache(&self);

    fn transcode(&self, keyframe: ThumbData, _target: &str) -> ThumbData {
        keyframe
    }
}
