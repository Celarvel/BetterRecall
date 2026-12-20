// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate integration steps: signed outgoing webhooks and Home Assistant service calls (secrets by name from DPAPI).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use br_core::integration_secrets::IntegrationSecrets;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use super::actions::{GateConfig, check_https_rule, http_send};
use super::model::{HttpMethod, extract_http_host, is_local_host};

pub const MAX_WEBHOOK_BODY: usize = 60 * 1024;
pub const MAX_HA_DATA: usize = 16 * 1024;
pub const SIGNATURE_HEADER: &str = "X-BetterRecall-Signature";

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0u8; BLOCK];
    let mut opad = [0u8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] = k[i] ^ 0x36;
        opad[i] = k[i] ^ 0x5c;
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    // PRIVACY: wipe key-derived pads before returning the tag.
    k.zeroize();
    ipad.zeroize();
    opad.zeroize();
    outer.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn webhook_body(event: &str, time: &str, data: &str) -> String {
    let parsed = if data.trim().is_empty() {
        Value::Null
    } else {
        match serde_json::from_str::<Value>(data) {
            Ok(v) => v,
            Err(_) => Value::String(data.to_string()),
        }
    };
    json!({ "event": event, "time": time, "source": "BetterRecall", "data": parsed }).to_string()
}

pub fn home_assistant_service_url(base: &str, service: &str) -> Option<String> {
    let (domain, name) = service.split_once('.')?;
    let base = base.trim().trim_end_matches('/');
    extract_http_host(base)?;
    Some(format!("{base}/api/services/{domain}/{name}"))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_webhook(
    url: &str,
    secret: Option<&str>,
    event: &str,
    data: &str,
    timeout_ms: Option<u64>,
    cfg: &GateConfig,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if !cfg.webhooks_out {
        return Err("Webhooks are off (Settings > Integrations)".to_string());
    }
    let Some(host) = extract_http_host(url) else {
        return Err("invalid webhook url".to_string());
    };
    let host_ok = is_local_host(&host)
        || cfg
            .allow_hosts
            .iter()
            .any(|h| h.trim().eq_ignore_ascii_case(&host));
    if !host_ok {
        return Err("host not allowed".to_string());
    }
    check_https_rule(url, &host)?;
    let time = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let body = webhook_body(event, &time, data);
    if body.len() > MAX_WEBHOOK_BODY {
        return Err("webhook body is larger than 60 KB".to_string());
    }
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(name) = secret {
        let Some(mut key) = IntegrationSecrets::new(&cfg.data_home).read(name) else {
            return Err("webhook secret not found (Settings > Integrations)".to_string());
        };
        let tag = hmac_sha256(key.as_bytes(), body.as_bytes());
        // PRIVACY: the secret only signs; zeroize the plaintext copy right away.
        key.zeroize();
        headers.push((SIGNATURE_HEADER.to_string(), format!("sha256={}", hex(&tag))));
    }
    http_send(url, &host, HttpMethod::Post, Some(&body), &headers, timeout_ms, deadline, cancel, shutdown)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_home_assistant(
    service: &str,
    data: &Value,
    timeout_ms: Option<u64>,
    cfg: &GateConfig,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if !cfg.home_assistant {
        return Err("Home Assistant is off (Settings > Integrations)".to_string());
    }
    let Some(url) = home_assistant_service_url(&cfg.home_assistant_url, service) else {
        return Err("Home Assistant URL is not set (Settings > Integrations)".to_string());
    };
    let Some(host) = extract_http_host(&url) else {
        return Err("Home Assistant URL is not set (Settings > Integrations)".to_string());
    };
    check_https_rule(&url, &host)?;
    let body = data.to_string();
    if body.len() > MAX_HA_DATA {
        return Err("home_assistant.data is larger than 16 KB".to_string());
    }
    let Some(mut token) = IntegrationSecrets::new(&cfg.data_home).read(IntegrationSecrets::HOME_ASSISTANT) else {
        return Err("Home Assistant token not set (Settings > Integrations)".to_string());
    };
    let headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Authorization".to_string(), format!("Bearer {token}")),
    ];
    // PRIVACY: drop the plaintext token copy; only the header buffer lives until the request ends.
    token.zeroize();
    let res = http_send(&url, &host, HttpMethod::Post, Some(&body), &headers, timeout_ms, deadline, cancel, shutdown);
    let mut headers = headers;
    for (_, v) in headers.iter_mut() {
        v.zeroize();
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc4231_case_2() {
        let _why = br_testwhy::why!("s20 verified 2026-12-21: webhook signature is HMAC-SHA256 (RFC 4231 case 2 vector)");
        let tag = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(hex(&tag), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn home_assistant_service_url_is_built_from_domain_and_service() {
        let _why = br_testwhy::why!("s20 verified 2026-12-21: home_assistant service maps to /api/services/<domain>/<service>");
        assert_eq!(
            home_assistant_service_url("http://homeassistant.local:8123/", "light.turn_on").as_deref(),
            Some("http://homeassistant.local:8123/api/services/light/turn_on")
        );
        assert_eq!(home_assistant_service_url("", "light.turn_on"), None);
    }
}
