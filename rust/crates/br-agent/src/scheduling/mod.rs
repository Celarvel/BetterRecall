// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

pub mod embedding_scheduler;
pub mod fullscreen;
pub mod gpu_apps;
pub mod governance;
pub mod reindex;

pub use embedding_scheduler::{EmbeddingScheduler, EmbeddingStore, index_queue_status};
pub use gpu_apps::GpuApps;
pub use governance::{
    Governance, GovernanceDecision, GovernanceInputs, SystemProbe, UserNotificationState,
};
pub use reindex::{
    PictureWrite,
    META_REINDEX_ACTIVE, RateTracker, ReindexRunner, ReindexStore, is_transient_ocr_error,
    map_gate_state, reindex_allowed,
};
