// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Shared blocking HTTPS model downloader and pinned catalog (`br-fetch`, stage I3).

pub mod catalog;
pub mod download;
pub mod error;
pub mod selection;
pub mod staged;

pub use catalog::{Catalog, CatalogFile, Component, LITE_EMBEDDER, ModelSet};
pub use download::{
    ComponentState, DOWNLOAD_LOCK_FILE, Downloader, FetchProgress, FreeSpaceFn, InstallOptions,
    InstallReport, ModelsDirLock, NoFetchProgress, StallPolicy, available_disk_space,
    finish_model_updates, install_components, installed_state, is_allowed_url, models_download_running, outdated_files, remaining_bytes, remaining_bytes_with,
    remove_components, remove_components_from_catalog,
};
pub use error::FetchError;
pub use selection::{
    Backend, HardwareProfile, SELECTION_FILE, Selection, prune_unwanted, remove_from_shared_folder, remove_old_models,
};
pub use staged::{
    Leftover, MAX_PLAN_BYTES, ModelPlan, PLAN_FORMAT, PlanComponent, STAGE_TIME_LIMIT, STAGED_DIR, Staged, discard_staged, has_staged,
    plan_for_installed, plan_for_set, settle_staged, stage, stage_later, stage_within, staged_plan, switch_staged, wants_staged,
};
