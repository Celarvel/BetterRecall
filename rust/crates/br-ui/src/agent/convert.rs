// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Wire-format request builders and response converters between `br_contracts` and `br-ui` models.

use br_contracts as c;
use br_contracts::dotnet_base64;
use br_contracts::framing::LineProtocol;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::mock::types as ui;

pub fn iso_utc(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn one_line(s: &str) -> String {
    s.split(['\r', '\n'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireSearchReq<'a> {
    q: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    app: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    site: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<Vec<&'static str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<&'static str>,
}

pub fn build_search_line(q: &ui::SearchQuery) -> String {
    let app = q.app.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let site = q.site.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let kind = q.kinds.as_ref().map(|ks| {
        ks.iter()
            .map(|k| match k {
                ui::CaptureKind::Audio => "audio",
                ui::CaptureKind::Replay => "replay",
                ui::CaptureKind::Screen => "screen",
            })
            .collect::<Vec<_>>()
    });
    let mode = match q.mode {
        ui::SearchMode::Hybrid => None,
        ui::SearchMode::Text => Some("text"),
        ui::SearchMode::Vector => Some("vector"),
    };
    let req = WireSearchReq {
        q: q.q.trim(),
        limit: Some(q.limit),
        from: q.from.map(iso_utc),
        to: q.to.map(iso_utc),
        app,
        site,
        kind,
        mode,
    };
    format!("search {}", serde_json::to_string(&req).unwrap_or_default())
}

#[derive(Serialize)]
struct PasswordReq<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<&'a str>,
    #[serde(rename = "new", skip_serializing_if = "Option::is_none")]
    next: Option<&'a str>,
}

pub fn password_json(current: Option<&str>, next: Option<&str>) -> String {
    serde_json::to_string(&PasswordReq { current, next }).unwrap_or_default()
}

#[derive(Serialize)]
struct ChatSendReq<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    chat: Option<&'a str>,
    text: &'a str,
}

pub fn chat_send_line(chat_id: Option<&str>, text: &str) -> String {
    format!(
        "chat send {}",
        serde_json::to_string(&ChatSendReq {
            chat: chat_id,
            text,
        })
        .unwrap_or_default()
    )
}

#[derive(Serialize)]
struct ChatApproveReq<'a> {
    token: &'a str,
    remove: &'a [String],
}

pub fn chat_approve_line(token: &str, remove: &[String]) -> String {
    format!(
        "chat approve {}",
        serde_json::to_string(&ChatApproveReq { token, remove }).unwrap_or_default()
    )
}

pub fn chat_deny_line(token: &str) -> String {
    format!("chat deny {token}")
}

#[derive(Serialize)]
struct ChatRenameReq<'a> {
    id: &'a str,
    title: &'a str,
}

pub fn chat_bypass_line(id: Option<&str>, on: bool) -> String {
    format!("chat bypass {}", serde_json::json!({ "id": id, "on": on }))
}

pub fn chat_rename_line(id: &str, title: &str) -> String {
    format!(
        "chat rename {}",
        serde_json::to_string(&ChatRenameReq { id, title }).unwrap_or_default()
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PassphraseVerifyReq<'a> {
    passphrase: &'a str,
    key_protection: &'a str,
}

pub fn passphrase_verify_line(passphrase: &str, key_protection: &str) -> String {
    format!(
        "passphrase verify {}",
        serde_json::to_string(&PassphraseVerifyReq { passphrase, key_protection }).unwrap_or_default()
    )
}

pub fn single_setting_json(dotted_key: &str, val: Value) -> Option<Value> {
    let parts: Vec<&str> = dotted_key.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let mut v = val;
    for p in parts.iter().rev() {
        let mut m = Map::new();
        m.insert((*p).to_string(), v);
        v = Value::Object(m);
    }
    Some(v)
}

pub fn settings_diff_value(original: &Value, edited: &Value) -> Value {
    match (original, edited) {
        (Value::Object(orig), Value::Object(edit)) => {
            let mut out = Map::new();
            for (k, v) in edit {
                match (orig.get(k), v) {
                    (Some(b @ Value::Object(_)), Value::Object(_)) => {
                        let sub = settings_diff_value(b, v);
                        if sub.as_object().is_some_and(|m| !m.is_empty()) {
                            out.insert(k.clone(), sub);
                        }
                    }
                    (Some(b), _) if b == v => {}
                    _ => {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }
            Value::Object(out)
        }
        _ => edited.clone(),
    }
}

pub fn settings_diff_request_line(diff: &Value) -> Result<Option<String>, &'static str> {
    let Some(obj) = diff.as_object() else {
        return Ok(None);
    };
    if obj.is_empty() {
        return Ok(None);
    }
    let line = format!("settings set {}", serde_json::to_string(diff).unwrap_or_default());
    if line.len() > LineProtocol::MAX_UI_REQUEST_BYTES {
        Err(LineProtocol::TOO_LONG_UI_ERROR)
    } else {
        Ok(Some(line))
    }
}

pub fn parse_thumb_data(d: &Value) -> Result<c::ThumbData, ()> {
    let obj = d.as_object().ok_or(())?;
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mime = obj
        .get("mime")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let width = obj.get("width").and_then(Value::as_i64).unwrap_or(0) as i32;
    let height = obj.get("height").and_then(Value::as_i64).unwrap_or(0) as i32;
    let b64_str = obj
        .get("bytes")
        .and_then(Value::as_str)
        .or_else(|| obj.get("base64").and_then(Value::as_str))
        .ok_or(())?;
    let bytes = dotnet_base64::decode(b64_str).map_err(|_| ())?;
    Ok(c::ThumbData {
        id,
        mime,
        width,
        height,
        bytes,
    })
}

pub fn parse_settings(d: &Value) -> Result<ui::Settings, serde_json::Error> {
    serde_json::from_value(d.clone())
}

pub fn to_ui_capture_kind(k: c::CaptureKind) -> ui::CaptureKind {
    match k {
        c::CaptureKind::Screen => ui::CaptureKind::Screen,
        c::CaptureKind::Audio => ui::CaptureKind::Audio,
        c::CaptureKind::Replay => ui::CaptureKind::Replay,
    }
}

pub fn to_ui_status(s: c::AgentStatus) -> ui::AgentStatus {
    ui::AgentStatus {
        capturing: s.capturing,
        paused: s.paused,
        paused_until: s.paused_until,
        pause_reason: s.pause_reason,
        locked: s.locked,
        unlocked_until: s.unlocked_until,
        audio: ui::AudioState {
            system: s.audio.system,
            mic: s.audio.mic,
            no_output_device: s.audio.no_output_device,
            no_mic_device: s.audio.no_mic_device,
            dropping: s.audio.dropping,
            models_missing: s.audio.models_missing,
        },
        queue: ui::QueueState {
            pending: s.queue.pending,
        },
        device: s.device,
        store: ui::StoreStats {
            rows: s.store.rows,
            bytes: s.store.bytes,
            thumb_bytes: s.store.thumb_bytes,
            oldest: s.store.oldest,
            newest: s.store.newest,
            pending_embeddings: s.store.pending_embeddings,
            vectors: s.store.vectors,
        },
        retention_days: s.retention_days,
        hotkeys_failed: s.hotkeys_failed.unwrap_or_default(),
        warnings: s.warnings.unwrap_or_default(),
        user_paused: s.user_paused,
        unlock_needs: s.unlock_needs.unwrap_or_else(|| "none".to_string()),
        pause_detail: s.pause_detail,
        wrong_account: s.wrong_account,
        developer_mode_used: s.developer_mode_used,
        reindex: s.reindex,
        gpu_yield: s.gpu_yield,
        capture_drops: s.capture_drops,
        replay_text: s.replay_text,
        index_queue: s.index_queue,
        nsfw_engine: s.nsfw_engine,
        amd_ep: s.amd_ep,
        fallbacks: s.fallbacks.unwrap_or_default(),
        excluded_visible: s.excluded_visible,
        bypass: s.bypass.unwrap_or_default(),
        bypass_programs: s.bypass_programs.unwrap_or_default(),
        update_offer: s.update_offer,
        exits: ui::AgentExits { gate_programs: s.gate_programs, gate_program_ran: s.gate_program_ran, network_folder: s.network_folder.map(|k| match k.as_str() {
            "replay.exportDir" => "replay.exportDir",
            "backup.folder" => "backup",
            _ => "gate.writeFolders",
        }) },
    }
}

pub fn to_ui_capture_meta(m: c::CaptureMeta) -> ui::CaptureMeta {
    ui::CaptureMeta {
        id: m.id,
        ts: m.ts,
        kind: to_ui_capture_kind(m.kind),
        app: m.app,
        title: m.title,
        monitor: m.monitor,
        duration_ms: m.duration_ms,
        has_thumb: m.has_thumb,
        embedded: m.embedded,
        site: m.site,
        replay_id: m.replay_id,
        replay_offset_ms: m.replay_offset_ms,
    }
}

pub fn to_ui_capture_detail(d: c::CaptureDetail) -> ui::CaptureDetail {
    ui::CaptureDetail {
        id: d.id,
        ts: d.ts,
        kind: to_ui_capture_kind(d.kind),
        app: d.app,
        title: d.title,
        text: d.text,
        has_thumb: d.has_thumb,
        duration_s: d.duration_s,
        site: d.site,
        replay_id: d.replay_id,
        replay_offset_ms: d.replay_offset_ms,
        fg_app: d.fg_app,
    }
}

pub fn to_ui_search_response(r: c::SearchResponse) -> ui::SearchResponse {
    ui::SearchResponse {
        count: r.count.max(0) as usize,
        truncated: r.truncated,
        took_ms: r.took_ms.max(0) as u64,
        results: r
            .results
            .into_iter()
            .map(|h| ui::SearchHit {
                id: h.id,
                ts: h.ts,
                kind: to_ui_capture_kind(h.kind),
                app: h.app,
                title: h.title,
                score: h.score,
                snippet: h.snippet,
                has_thumb: h.has_thumb,
                duration_s: h.duration_s,
                cosine: h.cosine,
                text_match: h.text_match,
                weak: h.weak,
                site: h.site,
                replay_id: h.replay_id,
                replay_offset_ms: h.replay_offset_ms,
            })
            .collect(),
        degraded: r.degraded,
    }
}

pub fn to_ui_facets(f: c::FacetsReply) -> ui::FacetsReply {
    ui::FacetsReply {
        apps: f
            .apps
            .into_iter()
            .map(|a| ui::FacetCount {
                name: a.name,
                count: a.count.max(0) as usize,
            })
            .collect(),
        sites: f
            .sites
            .into_iter()
            .map(|s| ui::FacetCount {
                name: s.name,
                count: s.count.max(0) as usize,
            })
            .collect(),
    }
}

pub fn to_ui_history(items: Vec<c::HistoryEntry>) -> Vec<ui::HistoryEntry> {
    items
        .into_iter()
        .map(|h| ui::HistoryEntry { q: h.q, ts: h.ts })
        .collect()
}

pub fn to_ui_purge_confirm(p: c::PurgeConfirmReply) -> ui::PurgeConfirmReply {
    ui::PurgeConfirmReply {
        confirm: p.confirm,
        rows: p.rows.map(|n| n.max(0) as usize),
    }
}

pub fn to_ui_export_result(e: c::ExportResult) -> ui::ExportResult {
    ui::ExportResult {
        count: e.count.max(0) as usize,
        images: e.images.max(0) as usize,
    }
}

pub fn to_ui_purge_all_result(p: c::PurgeResult) -> ui::PurgeAllResult {
    ui::PurgeAllResult {
        purged: p.purged.max(0) as usize,
        undeleted: p.undeleted.unwrap_or(0).max(0) as usize,
    }
}

pub fn to_ui_describe_preview(p: c::DescribePreview, capture_id: &str) -> ui::DescribePreview {
    ui::DescribePreview {
        token: p.token,
        provider: p.provider,
        model: p.model,
        endpoint: p.endpoint,
        mime: p.mime,
        width: p.width.max(0) as u32,
        height: p.height.max(0) as u32,
        redacted: p.redacted,
        redaction: p.redaction,
        capture_id: capture_id.to_string(),
        capture_title: String::new(),
        capture_app: String::new(),
        bytes: Some(p.bytes),
    }
}

pub fn to_ui_describe_result(r: c::DescribeResult) -> ui::DescribeResult {
    ui::DescribeResult {
        text: r.text,
        provider: r.provider,
        model: r.model,
        took_ms: r.took_ms.max(0) as u64,
    }
}

pub fn to_ui_replay(r: c::ReplayClip) -> ui::ReplayClip {
    ui::ReplayClip {
        id: r.id,
        ts: r.ts,
        duration_ms: r.duration_ms,
        bytes: r.bytes,
        encrypted: r.encrypted,
        path: r.path,
    }
}

pub fn to_ui_audit(a: c::AuditEntry) -> ui::AuditEntry {
    ui::AuditEntry {
        ts: a.ts,
        pipe: a.pipe,
        client_pid: a.client_pid,
        client_image: a.client_image,
        verb: a.verb,
        result_count: a.result_count,
        query_sha256: a.query_sha256,
    }
}

pub fn to_ui_password_status(p: c::PasswordStatus) -> ui::PasswordStatus {
    ui::PasswordStatus {
        set: p.set,
        hello_available: p.hello_available,
        retry_after_s: p.retry_after_s,
    }
}

pub fn to_ui_ai_usage(u: c::AiUsage) -> ui::AiUsage {
    ui::AiUsage {
        day: u.day,
        requests: u.requests,
        tokens: u.tokens,
        request_limit: u.request_limit,
        token_limit: u.token_limit,
    }
}

pub fn to_ui_ai_status(a: c::AiStatus) -> ui::AiStatus {
    ui::AiStatus {
        enabled: a.enabled,
        key_set: a.key_set,
        provider: a.provider,
        model: a.model,
        endpoint: a.endpoint,
        usage: a.usage.map(to_ui_ai_usage),
        local: a.local,
    }
}

pub fn to_ui_chat_source(s: c::ChatSource) -> ui::ChatSource {
    ui::ChatSource {
        id: s.id,
        ts: s.ts,
        kind: to_ui_capture_kind(s.kind),
        app: s.app,
        title: s.title,
        site: s.site,
        replay_id: s.replay_id,
        replay_offset_ms: s.replay_offset_ms,
        num: s.num,
    }
}

pub fn to_ui_chat_summary(s: c::ChatSummary) -> ui::ChatSummary {
    ui::ChatSummary {
        id: s.id,
        title: s.title,
        created: s.created,
        updated: s.updated,
        messages: s.messages.max(0) as usize,
    }
}

pub fn to_ui_chat_detail(d: c::ChatDetail) -> ui::ChatDetail {
    ui::ChatDetail {
        chat: to_ui_chat_summary(d.chat),
        messages: d
            .messages
            .into_iter()
            .map(|m| ui::ChatMessage {
                seq: m.seq.max(0) as usize,
                ts: m.ts,
                role: m.role,
                text: m.text,
                sources: m.sources.unwrap_or_default().into_iter().map(to_ui_chat_source).collect(),
                work: m.work.unwrap_or_default(),
            })
            .collect(),
        approved: d.approved,
        shared: d.shared,
        bypass: d.bypass,
    }
}

pub fn to_ui_bench_result(b: c::BenchResult) -> ui::BenchResult {
    ui::BenchResult {
        chosen: b.chosen,
        devices: b
            .devices
            .into_iter()
            .map(|d| ui::BenchDevice {
                device: d.device,
                ep: d.ep,
                ok: d.ok,
                image_ms: d.image_ms,
                text_ms: d.text_ms,
                cosine: d.cosine,
                error: d.error,
                model: d.model,
                compile_ms: d.compile_ms,
                adapter: d.adapter,
                mem_mb: d.mem_mb,
            })
            .collect(),
        tokens: b
            .tokens
            .unwrap_or_default()
            .into_iter()
            .map(|t| ui::TokenBench {
                device: t.device,
                image_tokens: t.image_tokens,
                image_ms: t.image_ms,
            })
            .collect(),
        nsfw: b.nsfw.unwrap_or_default(),
        ocr: b.ocr.unwrap_or_default(),
        whisper: b.whisper.unwrap_or_default(),
        ner: b.ner.unwrap_or_default(),
    }
}

pub fn to_ui_bench_report(r: c::BenchReport) -> ui::BenchReport {
    ui::BenchReport {
        ts: r.ts,
        took_ms: r.took_ms,
        hardware: ui::HardwareInfo {
            cpu: r.hardware.cpu,
            cores: r.hardware.cores,
            threads: r.hardware.threads,
            ram_mb: r.hardware.ram_mb,
            has_battery: r.hardware.has_battery,
            gpus: r
                .hardware
                .gpus
                .into_iter()
                .map(|g| ui::GpuInfo {
                    name: g.name,
                    vendor: g.vendor,
                    integrated: g.integrated,
                    vram_mb: g.vram_mb,
                    luid: g.luid,
                    driver: g.driver,
                    codecs: g.codecs,
                })
                .collect(),
            npu: r.hardware.npu.map(|n| ui::NpuInfo {
                name: n.name,
                driver: n.driver,
            }),
            monitors: r
                .hardware
                .monitors
                .into_iter()
                .map(|m| ui::MonitorInfo {
                    index: m.index,
                    width: m.width,
                    height: m.height,
                    refresh_hz: m.refresh_hz,
                    adapter: m.adapter,
                })
                .collect(),
            os: r.hardware.os,
        },
        inference: r.inference.map(to_ui_bench_result),
        encoders: r
            .encoders
            .into_iter()
            .map(|e| ui::EncoderBench {
                adapter: e.adapter,
                codec: e.codec,
                api: e.api,
                layout: e.layout,
                width: e.width,
                height: e.height,
                fps: e.fps,
                ok: e.ok,
                encode_ms_p95: e.encode_ms_p95,
                cpu_percent: e.cpu_percent,
                working_set_mb: e.working_set_mb,
                error: e.error,
            })
            .collect(),
        replay_skipped: r.replay_skipped,
        capture: r.capture.map(|c| ui::CaptureBench {
            tick_ms: c.tick_ms,
            keyframe_encode_ms: c.keyframe_encode_ms,
            cross_adapter_ms: c.cross_adapter_ms,
            keyframe_encoder: c.keyframe_encoder,
        }),
        search: r.search.map(|s| ui::SearchBench {
            rows: s.rows,
            vector_ms: s.vector_ms,
            hybrid_ms: s.hybrid_ms,
        }),
        recommendations: r
            .recommendations
            .into_iter()
            .map(|rec| ui::Recommendation {
                key: rec.key,
                value: rec.value,
                current: rec.current,
                reason: rec.reason,
                args: rec.args,
                needs_confirm: rec.needs_confirm,
            })
            .collect(),
        undo: r.undo,
    }
}

pub fn read_models_list(d: &serde_json::Value) -> Result<ui::ModelsList, ()> {
    let m: c::ModelsList = serde_json::from_value(d.clone()).map_err(|_| ())?;
    let mut list = to_ui_models_list(m);
    list.agent_download = d.get("agentDownload").and_then(|a| {
        Some(ui::AgentDownload {
            target: a.get("target")?.as_str()?.to_string(),
            progress: serde_json::from_value(a.get("progress")?.clone()).ok()?,
        })
    });
    Ok(list)
}

fn to_ui_models_list(m: c::ModelsList) -> ui::ModelsList {
    ui::ModelsList {
        models_dir: m.models_dir,
        repo: m.repo,
        revision: m.revision,
        components: m
            .components
            .into_iter()
            .map(|comp| ui::ModelComponent {
                id: comp.id,
                title: comp.title,
                description: comp.description,
                sets: comp.sets,
                bytes: comp.bytes.min(i64::MAX as u64) as i64,
                state: comp.state,
                update_pending: comp.update_pending,
            })
            .collect(),
        full_bytes: m.full_bytes.min(i64::MAX as u64) as i64,
        minimal_bytes: m.minimal_bytes.min(i64::MAX as u64) as i64,
        lite_bytes: m.lite_bytes.min(i64::MAX as u64) as i64,
        variant_bytes: m.variant_bytes.min(i64::MAX as u64) as i64,
        free_bytes: m.free_bytes.min(i64::MAX as u64) as i64,
        downloading: m.downloading,
        needed: m
            .needed
            .into_iter()
            .map(|n| ui::NeededModel {
                id: n.id,
                title: n.title,
                bytes: n.bytes.min(i64::MAX as u64) as i64,
                later: n.later,
            })
            .collect(),
        waits_for_unmetered: m.waits_for_unmetered,
        agent_download: None,
    }
}

pub fn to_ui_update_status(u: c::UpdateStatus) -> ui::UpdateStatus {
    ui::UpdateStatus {
        current_version: u.current_version,
        latest_version: u.latest_version,
        available: u.available,
        can_install: u.can_install,
        reason: u.reason,
        notes_url: u.notes_url,
        published_at: u.published_at,
        installer_bytes: u.installer_bytes.map(|b| b.min(i64::MAX as u64) as i64),
        state: u.state,
        downloaded_version: u.downloaded_version,
        last_check: u.last_check,
        auto: u.auto,
        error: u.error,
        trust_version: u.trust_version,
        trust_expires: u.trust_expires,
        trust_expiring_soon: u.trust_expiring_soon,
        installed_signed_by: u.installed_signed_by,
        latest_signed_by: u.latest_signed_by,
        waits_for_unmetered: u.waits_for_unmetered,
        metered_download: u.metered_download,
        model_bytes: u.model_bytes.map(|b| b.min(i64::MAX as u64) as i64),
        last_result: u.last_result.clone(),
    }
}
