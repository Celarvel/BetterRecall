// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate integration steps: signed outgoing webhooks and Home Assistant service calls (secrets by name from DPAPI).

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use br_core::integration_secrets::IntegrationSecrets;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use super::actions::{GateConfig, check_https_rule, http_send};
use super::model::{HttpMethod, extract_http_host, is_local_host};

pub const MAX_WEBHOOK_BODY: usize = 60 * 1024;
pub const MAX_HA_DATA: usize = 16 * 1024;
pub const SIGNATURE_HEADER: &str = "X-BetterRecall-Signature";
pub const WEBHOOK_BACKOFF_MS: [u64; 2] = [1_000, 4_000];
pub const FAILURES_BEFORE_ALERT: u32 = 3;
pub const WEBHOOK_FALLBACK_ID: &str = "integration-webhook";
pub const HOME_ASSISTANT_FALLBACK_ID: &str = "integration-home-assistant";
pub const WEBHOOKS_OFF: &str = "Webhooks are off (Settings > Integrations)";
pub const HOME_ASSISTANT_OFF: &str = "Home Assistant is off (Settings > Integrations)";
pub const HTTP_OFF: &str = "HTTP to hosts off this PC is off (Settings > Integrations)";

#[derive(Default)]
pub(crate) struct IntegrationSwitches {
    http: AtomicBool,
    webhooks: AtomicBool,
    home_assistant: AtomicBool,
    allow_hosts: Mutex<Vec<String>>,
}

impl IntegrationSwitches {
    pub fn from_cfg(cfg: &GateConfig) -> Self {
        let s = Self::default();
        s.store(cfg);
        s
    }

    pub fn store(&self, cfg: &GateConfig) {
        self.http.store(cfg.http_out, Ordering::Release);
        self.webhooks.store(cfg.webhooks_out, Ordering::Release);
        self.home_assistant.store(cfg.home_assistant, Ordering::Release);
        *self.allow_hosts.lock().unwrap_or_else(|e| e.into_inner()) = cfg.allow_hosts.clone();
        if !cfg.webhooks_out {
            clear_webhook_alert();
        }
        if !cfg.home_assistant {
            clear_home_assistant_alert();
        }
    }

    pub fn http(&self) -> bool {
        self.http.load(Ordering::Acquire)
    }

    pub fn webhooks(&self) -> bool {
        self.webhooks.load(Ordering::Acquire)
    }

    pub fn home_assistant(&self) -> bool {
        self.home_assistant.load(Ordering::Acquire)
    }

    pub fn apply(&self, cfg: &mut GateConfig) {
        cfg.http_out &= self.http();
        cfg.webhooks_out &= self.webhooks();
        cfg.home_assistant &= self.home_assistant();
        cfg.allow_hosts = self
            .allow_hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
    }
}

static WEBHOOK_FAILURES: AtomicU32 = AtomicU32::new(0);
static HOME_ASSISTANT_FAILURES: AtomicU32 = AtomicU32::new(0);

pub(crate) fn clear_webhook_alert() {
    WEBHOOK_FAILURES.store(0, Ordering::Release);
    crate::host::fallbacks::clear(WEBHOOK_FALLBACK_ID);
}

pub(crate) fn clear_home_assistant_alert() {
    HOME_ASSISTANT_FAILURES.store(0, Ordering::Release);
    crate::host::fallbacks::clear(HOME_ASSISTANT_FALLBACK_ID);
}

pub(crate) fn clear_all_alerts() {
    clear_webhook_alert();
    clear_home_assistant_alert();
    crate::host::fallbacks::clear(super::ha_watch::HA_LINK_FALLBACK_ID);
}

pub(crate) fn refused_status(reply: &Value) -> Option<u64> {
    reply.get("status").and_then(Value::as_u64).filter(|c| *c >= 400)
}

fn is_delivery_failure(res: &Result<Value, String>) -> bool {
    match res {
        Ok(v) => v.get("status").and_then(Value::as_u64).is_some_and(|c| c >= 500),
        Err(e) => e == "http error" || e == "timed out",
    }
}

pub(crate) fn note_delivery(fallback_id: &str, res: &Result<Value, String>) {
    let counter = if fallback_id == WEBHOOK_FALLBACK_ID {
        &WEBHOOK_FAILURES
    } else {
        &HOME_ASSISTANT_FAILURES
    };
    if is_delivery_failure(res) {
        let n = counter.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        if n >= FAILURES_BEFORE_ALERT {
            let what = if fallback_id == WEBHOOK_FALLBACK_ID {
                "webhook calls fail"
            } else {
                "Home Assistant calls fail"
            };
            crate::host::fallbacks::set(fallback_id, what, None, n);
        }
    } else if res.is_ok() {
        counter.store(0, Ordering::Release);
        crate::host::fallbacks::clear(fallback_id);
    }
}

pub(crate) fn result_summary(res: &Result<Value, String>, classify: impl Fn(&str) -> String) -> String {
    match res {
        Ok(v) => match v.get("status").and_then(Value::as_u64) {
            Some(code) => format!("status {code}"),
            None => "ok".to_string(),
        },
        Err(e) => classify(e),
    }
}

fn sleep_cancellable(ms: u64, deadline: Instant, cancel: &Arc<AtomicBool>, shutdown: &Arc<AtomicBool>, still_on: &dyn Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_millis(ms);
    if until >= deadline {
        return false;
    }
    while Instant::now() < until {
        if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) || !still_on() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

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
    switches: &IntegrationSwitches,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if !cfg.webhooks_out || !switches.webhooks() {
        return Err(WEBHOOKS_OFF.to_string());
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
    let still_on = || switches.webhooks();
    let mut attempt = 0usize;
    loop {
        if !still_on() {
            return Err(WEBHOOKS_OFF.to_string());
        }
        let res = http_send(url, &host, HttpMethod::Post, Some(&body), &headers, timeout_ms, deadline, cancel, shutdown);
        if !still_on() {
            return Err(WEBHOOKS_OFF.to_string());
        }
        let retry = is_delivery_failure(&res) && res.as_ref().err().is_none_or(|e| e != "timed out");
        match WEBHOOK_BACKOFF_MS.get(attempt) {
            Some(&wait) if retry && sleep_cancellable(wait, deadline, cancel, shutdown, &still_on) => attempt += 1,
            _ => return res,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_home_assistant(
    service: &str,
    data: &Value,
    timeout_ms: Option<u64>,
    cfg: &GateConfig,
    switches: &IntegrationSwitches,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    if !cfg.home_assistant || !switches.home_assistant() {
        return Err(HOME_ASSISTANT_OFF.to_string());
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
    let res = if switches.home_assistant() {
        http_send(&url, &host, HttpMethod::Post, Some(&body), &headers, timeout_ms, deadline, cancel, shutdown)
    } else {
        Err(HOME_ASSISTANT_OFF.to_string())
    };
    let res = res.and_then(|v| if switches.home_assistant() { Ok(v) } else { Err(HOME_ASSISTANT_OFF.to_string()) });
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
