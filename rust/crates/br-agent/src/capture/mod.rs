// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Desktop capture, smart change detection, keyframe encoding, and pipeline (`Capture\`).

pub mod av1;
pub mod capture_service;
pub mod change_gate;
pub mod change_map;
pub mod desktop;
pub mod dhash;
pub mod encode_governor;
pub mod gpu_devices;
pub mod image_codec;
pub mod keyframe_encoder;
pub mod keyframe_pipeline;
pub mod monitor_selection;
pub mod output_capture;
pub mod output_rotation;
pub mod video_scaler;
pub mod wgc_borderless;
pub mod wgc_capture;

pub use av1::{Av1, BitReader, Obu, SeqInfo};
pub use capture_service::{CaptureService, CaptureServiceOptions};
pub use change_gate::ChangeGate;
pub use desktop::DesktopCells;
pub use change_map::{CapturePolicy, ChangeMap, ChangeResult, KeepReason};
pub use dhash::{DHash, DedupFilter};
pub use encode_governor::{EncodeGovernor, EncodeLevel};
pub use gpu_devices::{
    AdapterCandidate, AdapterInfo, GpuDevice, GpuDeviceCache, GpuDevices, OutputInfo,
    candidate_adapters, dedupe_outputs, normalize_refresh, refresh_hz,
};
pub use image_codec::{ImageCodec, ImageCodecDecoder};
pub use keyframe_encoder::KeyframeEncoder;
pub use keyframe_pipeline::{
    KeyframePipeline, KeyframeReader, KeyframeStore, KeyframeStoreError, OcrHealth, ReplaySample,
    ReplaySampleSink, WorkerKeyframeReader,
};
pub use monitor_selection::{MonitorPin, MonitorSelection};
pub use output_capture::{
    BackendKind, CaptureFailure, DirtyMapper, DownLog, DownReason, FramePacer, KeyframeGrab,
    KeyframeRequest, OutputCapture, SwitchInput, WGC_AFTER_BARREN, WGC_TRIAL_FIRST_MS, WGC_AFTER_NO_FIRST_FRAME_MS,
    WGC_AFTER_UNSUPPORTED, apply_switch_decision, counted_losses, duplication_trial_due, next_backend, next_trial_wait, wgc_must_stop, wgc_wanted,
};
pub use output_rotation::OutputRotation;
pub use video_scaler::{VideoScaler, VideoScalerError, VideoScalerParams};
pub use wgc_borderless::{Borderless, BorderlessGate, BorderlessGateOps, BorderlessState};
pub use wgc_capture::{WgcCapture, WgcFrame};
