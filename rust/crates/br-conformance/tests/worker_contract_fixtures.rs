// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Port of tests/BetterRecall.Worker.Tests/ContractFixtureTests.cs: builds each wire type from
//! br_contracts with fixed values, serializes it the way the exes do (`to_json_string`) and
//! compares byte for byte with `tests/fixtures/contracts/<Name>.json` at the repo root.
//! The MCP tool list is compared as the br-mcp server sends it. `BR_UPDATE_FIXTURES=1` rewrites
//! the fixtures instead.

use std::fs;

use br_conformance::worker::repo_root;
use br_contracts::{
    AgentStatus, AudioState, BenchDevice, BenchResult, CaptureKind, Envelope, ModelComponent,
    ModelsList, ModelsProgress, OcrEntity, OcrLine, OcrResult, QueueState, SearchHit,
    SearchResponse, Settings, StoreStats, TokenBench, TranscribeResult, TranscriptSegment,
    UpdateProgress, UpdateStatus, WorkerHello, WorkerRequest, WorkerResponse, to_json_string,
};
use chrono::{DateTime, TimeZone, Utc};
use serde::Serialize;

fn ser<T: Serialize>(v: &T) -> String {
    to_json_string(v).expect("serialize contract")
}

fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32, ms: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, s)
        .single()
        .expect("valid date")
        + chrono::Duration::milliseconds(ms)
}

/// The MCP tool list is TOOLS_JSON in br-mcp's server.rs, sent by the server with the whitespace
/// outside strings removed (`compact_tools_json`); the fixture wraps it as `{"tools":[...]}`.
fn mcp_tool_list() -> String {
    let path = repo_root()
        .join("rust")
        .join("crates")
        .join("br-mcp")
        .join("src")
        .join("server.rs");
    let src = fs::read_to_string(&path).expect("read br-mcp server.rs");
    const START: &str = "const TOOLS_JSON: &'static str = r#\"";
    let start = src
        .find(START)
        .expect("TOOLS_JSON start marker not found in server.rs")
        + START.len();
    let end = start
        + src[start..]
            .find("\"#;")
            .expect("TOOLS_JSON end marker not found in server.rs");
    let raw = &src[start..end];
    // Since 0.4.3 (no C# server to match byte for byte) the fixture is the contract type's own
    // form: TOOLS_JSON must parse as br-contracts McpToolList and serialize the way it does.
    let list: br_contracts::McpToolList = serde_json::from_str(&format!(r#"{{"tools":{raw}}}"#))
        .expect("TOOLS_JSON parses as McpToolList");
    br_contracts::to_json_string(&list).expect("serialize McpToolList")
}

fn compare(fixtures: &[(&str, String)]) {
    let dir = repo_root().join("tests").join("fixtures").join("contracts");
    let update = std::env::var("BR_UPDATE_FIXTURES").as_deref() == Ok("1");
    if update {
        fs::create_dir_all(&dir).expect("create fixtures dir");
    }
    let mut mismatched = Vec::new();
    for (name, json) in fixtures {
        let path = dir.join(format!("{name}.json"));
        if update {
            fs::write(&path, json).expect("write fixture");
        }
        let on_disk = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("Missing contract fixture: {}: {e}", path.display()));
        if *json != on_disk {
            eprintln!("{name}:\n  built:   {json}\n  fixture: {on_disk}");
            mismatched.push(*name);
        }
    }
    assert!(mismatched.is_empty(), "fixtures differ: {mismatched:?}");
}

/// Split out of the C# test (it checked this fixture in the same loop) so a stale tool list does
/// not hide the wire-type checks.
#[test]
fn mcp_tool_list_fixture_matches_tools_json() {
    compare(&[("McpToolList", mcp_tool_list())]);
}

fn bench_gpu() -> BenchDevice {
    BenchDevice {
        device: "GPU".into(),
        ep: "OpenVINO".into(),
        ok: true,
        image_ms: 0.0,
        text_ms: 3.5,
        cosine: 1.0,
        error: None,
        model: Some("embeddinggemma-2".into()),
        text_device: Some("CPU".into()),
        compile_ms: Some(420.0),
        adapter: Some("Intel(R) Arc(TM) Graphics".into()),
        adapter_auto: true,
    }
}

fn entity() -> OcrEntity {
    OcrEntity {
        start: 0,
        length: 8,
        label: "person".into(),
        score: 0.95,
    }
}

fn jane_line() -> OcrLine {
    OcrLine {
        text: "Jane Doe".into(),
        x: 8,
        y: 12,
        w: 80,
        h: 16,
        confidence: 1.0,
        cuts: vec![8, 18, 28, 38, 48, 58, 68, 78, 88],
        entities: Some(vec![entity()]),
    }
}

fn segment() -> TranscriptSegment {
    TranscriptSegment {
        start_ms: 120,
        end_ms: 1840,
        text: "hello world".into(),
    }
}

#[test]
fn worker_contract_fixtures_match_contracts_json() {
    let fixtures: Vec<(&str, String)> = vec![
        (
            "WorkerRequest",
            ser(&WorkerRequest {
                id: 42,
                op: "embed_image".into(),
                format: Some("bgra8".into()),
                width: Some(1280),
                height: Some(720),
                stride: Some(5120),
                text: Some("quarterly sales".into()),
                kind: Some("query".into()),
                sample_rate: Some(16000),
                channels: Some(1),
                source: Some("mic".into()),
                language: Some("en".into()),
                nsfw: Some(0.8),
                nsfw_grid: Some(2),
                nsfw_detector: Some(0.4),
                entities: Some(true),
                retry_boxes: None,
                max_explore: None,
                recogniser_unload_s: None,
            }),
        ),
        (
            "WorkerResponse",
            ser(&WorkerResponse {
                dim: Some(768),
                ms: Some(12.5),
                model: Some("google/embeddinggemma-2".into()),
                revision: Some("rev1".into()),
                device: Some("NPU".into()),
                ..WorkerResponse::ok(42)
            }),
        ),
        (
            "WorkerHello",
            ser(&WorkerHello {
                protocol: 1,
                device: "NPU".into(),
                ep: "OpenVINO".into(),
                model: "google/embeddinggemma-2".into(),
                revision: "rev1".into(),
                dim: 768,
                asr: false,
                vad: true,
                missing: vec!["whisper-large-v3-turbo".into()],
                nsfw_device: Some("NPU".into()),
                ocr_device: Some("onnx iGPU".into()),
                image_embedding: None,
                ocr_model: None,
                text_revision: None,
            }),
        ),
        ("TranscriptSegment", ser(&segment())),
        (
            "TranscribeResult",
            ser(&TranscribeResult {
                speech: true,
                text: "hello world".into(),
                language: "en".into(),
                segments: vec![segment()],
                ms: 45,
                speech_ms: 1720,
            }),
        ),
        ("BenchDevice", ser(&bench_gpu())),
        (
            "TokenBench",
            ser(&TokenBench {
                device: "NPU".into(),
                image_tokens: 140,
                image_ms: 12.3,
            }),
        ),
        (
            "BenchResult",
            ser(&BenchResult {
                chosen: "GPU".into(),
                devices: vec![
                    bench_gpu(),
                    BenchDevice {
                        device: "NPU".into(),
                        ep: "OpenVINO".into(),
                        ok: false,
                        image_ms: 0.0,
                        text_ms: 0.0,
                        cosine: 0.0,
                        error: Some("NPU compile failed.".into()),
                        model: Some("embeddinggemma-2".into()),
                        text_device: None,
                        compile_ms: None,
                        adapter: None,
                        adapter_auto: false,
                    },
                ],
                tokens: Some(vec![TokenBench {
                    device: "GPU".into(),
                    image_tokens: 140,
                    image_ms: 12.3,
                }]),
                chosen_adapter: Some("Intel(R) Arc(TM) Graphics".into()),
            }),
        ),
        ("OcrEntity", ser(&entity())),
        ("OcrLine", ser(&jane_line())),
        (
            "OcrResult",
            ser(&OcrResult {
                lines: vec![
                    jane_line(),
                    OcrLine {
                        text: "ok".into(),
                        x: 8,
                        y: 36,
                        w: 20,
                        h: 16,
                        confidence: 0.98,
                        cuts: vec![8, 18, 28],
                        entities: None,
                    },
                ],
                engine: "onnx".into(),
                ms: 18.25,
                entities_missing: false,
            }),
        ),
        ("Settings", ser(&Settings::default())),
        (
            "AgentStatus",
            ser(&AgentStatus {
                capturing: true,
                paused: false,
                paused_until: None,
                pause_reason: None,
                locked: false,
                unlocked_until: Some(utc(2026, 11, 21, 10, 15, 0, 0)),
                audio: AudioState {
                    system: false,
                    mic: true,
                    ..Default::default()
                },
                queue: QueueState { pending: 3 },
                device: "NPU".into(),
                store: StoreStats {
                    rows: 120,
                    bytes: 65536,
                    thumb_bytes: 4096,
                    oldest: Some(utc(2026, 11, 1, 8, 30, 0, 0)),
                    newest: Some(utc(2026, 11, 21, 9, 59, 30, 500)),
                    pending_embeddings: 2,
                    pending_new: 0,
                    vectors: 118,
                },
                retention_days: 30,
                hotkeys_failed: None,
                warnings: Some(vec!["ocr-failing".into()]),
                user_paused: false,
                unlock_needs: Some("none".into()),
                pause_detail: None,
                wrong_account: false,
                developer_mode_used: false,
                reindex: None,
                gpu_yield: None,
                ocr_not_installed: false,
                capture_drops: None,
                replay_text: None,
                wgc_border: None,
            }),
        ),
        (
            "SearchResponse",
            ser(&SearchResponse {
                count: 2,
                truncated: false,
                took_ms: 14,
                results: vec![
                    SearchHit {
                        id: "s_01ABC".into(),
                        ts: utc(2026, 11, 21, 9, 30, 0, 0),
                        kind: CaptureKind::Screen,
                        app: "chrome.exe".into(),
                        title: "Quarterly report".into(),
                        score: 0.875,
                        snippet: "...quarterly revenue...".into(),
                        has_thumb: true,
                        duration_s: None,
                        cosine: Some(0.9),
                        text_match: true,
                        weak: false,
                        site: "docs.example.com".into(),
                        replay_id: None,
                        replay_offset_ms: None,
                    },
                    SearchHit {
                        id: "r_01DEF".into(),
                        ts: utc(2026, 11, 21, 9, 45, 12, 250),
                        kind: CaptureKind::Replay,
                        app: "code.exe".into(),
                        title: "main.rs".into(),
                        score: 0.5,
                        snippet: "fn main()".into(),
                        has_thumb: true,
                        duration_s: None,
                        cosine: Some(0.5),
                        text_match: false,
                        weak: true,
                        site: String::new(),
                        replay_id: Some("20261121T094500Z".into()),
                        replay_offset_ms: Some(12250),
                    },
                ],
                degraded: None,
                has_more: false,
            }),
        ),
        ("ErrorReply", Envelope::error("Store is locked.")),
        (
            "ModelsList",
            ser(&ModelsList {
                models_dir: r"C:\BetterRecall\models".into(),
                repo: "lnminh1411/BetterRecall-models".into(),
                revision: "893eb2c63a11443e9f5061745c69ecbd5e1bd16a".into(),
                components: vec![
                    ModelComponent {
                        id: "embeddinggemma-2".into(),
                        title: "EmbeddingGemma 2".into(),
                        description: "Search".into(),
                        sets: vec!["full".into(), "minimal".into()],
                        bytes: 2_782_236_945,
                        state: "complete".into(),
                    },
                    ModelComponent {
                        id: "silero-vad".into(),
                        title: "Silero VAD".into(),
                        description: "Speech detection for transcription".into(),
                        sets: vec!["full".into()],
                        bytes: 2_329_089,
                        state: "missing".into(),
                    },
                ],
                full_bytes: 6_555_959_572,
                minimal_bytes: 3_476_218_217,
                lite_bytes: 0,
                free_bytes: 53_687_091_200,
                downloading: false,
                needed: Vec::new(),
            }),
        ),
        (
            "ModelsProgress",
            ser(&ModelsProgress {
                phase: "downloading".into(),
                done_bytes: 524_288_000,
                total_bytes: 2_782_236_945,
                file: Some("embeddinggemma-2/vision.onnx".into()),
                error: None,
            }),
        ),
        (
            "UpdateStatus",
            ser(&UpdateStatus {
                current_version: "0.3.0-dev".into(),
                latest_version: Some("0.3.0".into()),
                available: true,
                can_install: true,
                reason: None,
                notes_url: Some(
                    "https://github.com/lnminh1411/BetterRecall/releases/tag/v0.3.0".into(),
                ),
                published_at: Some(utc(2026, 11, 22, 10, 0, 0, 0)),
                installer_bytes: Some(125_829_120),
                state: "idle".into(),
                downloaded_version: None,
                last_check: Some(utc(2026, 11, 22, 10, 5, 0, 0)),
                auto: false,
                error: None,
                trust_version: None,
                trust_expires: None,
                trust_expiring_soon: false,
                installed_signed_by: None,
                latest_signed_by: None,
            }),
        ),
        (
            "UpdateProgress",
            ser(&UpdateProgress {
                phase: "downloading".into(),
                done_bytes: 52_428_800,
                total_bytes: 125_829_120,
                error: None,
            }),
        ),
    ];
    compare(&fixtures);
}
