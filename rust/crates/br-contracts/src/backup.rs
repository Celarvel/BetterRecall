// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Backup and restore: what the window asks for and what the agent answers.

use serde::{Deserialize, Serialize};

pub const BACKUP_EXTENSION: &str = "brarchive";
pub const BACKUP_DAYS: [i32; 4] = [0, 1, 3, 7];
pub const BACKUP_PASSWORD_MIN: usize = 8;
pub const BACKUP_PASSWORD_MAX: usize = 1024;
pub const BACKUP_KEEP: usize = 3;
pub const EARLIER_HISTORY_DAYS: i64 = 7;

pub fn backup_password_ok(p: &str) -> bool {
    (BACKUP_PASSWORD_MIN..=BACKUP_PASSWORD_MAX).contains(&p.chars().count()) && !p.trim().is_empty()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupPhase {
    Writing,
    Checking,
    Restoring,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRunning {
    pub phase: BackupPhase,
    pub done: u64,
    pub total: u64,
    pub automatic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupMade {
    pub at_ms: i64,
    pub path: String,
    pub bytes: u64,
    pub automatic: bool,
    #[serde(default)]
    pub months_left_out: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupFailed {
    pub at_ms: i64,
    pub text: String,
    pub automatic: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RestorePhase {
    Ready,
    Swapping,
    Restored,
    Undo,
    Undoing,
    Failed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecoveryCode {
    #[default]
    Same,
    Other,
    Gone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreState {
    pub phase: RestorePhase,
    pub backup_ms: i64,
    pub captures: i64,
    #[serde(default)]
    pub restored_ms: Option<i64>,
    #[serde(default)]
    pub earlier_kept: bool,
    #[serde(default)]
    pub not_taken: Vec<String>,
    #[serde(default)]
    pub rules_off: bool,
    #[serde(default)]
    pub passphrase_off: bool,
    #[serde(default)]
    pub no_password: bool,
    #[serde(default)]
    pub password_was_asked: bool,
    #[serde(default)]
    pub closed: bool,
    #[serde(default)]
    pub earlier_passphrase: bool,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub recovery: RecoveryCode,
    #[serde(default)]
    pub recovery_mark: String,
    #[serde(default)]
    pub why: Option<String>,
    #[serde(default)]
    pub before: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupStatus {
    pub password_set_ms: Option<i64>,
    pub password_wait_s: i32,
    pub folder: String,
    pub folder_network: bool,
    pub folder_synced: bool,
    pub every_days: i32,
    pub can_check_identity: bool,
    pub last: Option<BackupMade>,
    pub failed: Option<BackupFailed>,
    pub running: Option<BackupRunning>,
    pub restore: Option<RestoreState>,
    pub restore_failed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    pub created_ms: i64,
    pub app_version: String,
    pub bytes: u64,
    pub captures: i64,
    pub oldest_ms: Option<i64>,
    pub newest_ms: Option<i64>,
    pub months_left_out: usize,
    pub retention_days: i32,
    pub passphrase_off: bool,
    pub no_password: bool,
    pub password_was_asked: bool,
    #[serde(default)]
    pub recovery: RecoveryCode,
    #[serde(default)]
    pub stricter_filter: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreRequest {
    pub path: String,
    pub password: String,
}
