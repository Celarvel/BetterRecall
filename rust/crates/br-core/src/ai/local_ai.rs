// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Local AI server probe: loopback port detection, OpenAI `/v1/models` listing, Ollama native fallback (`/api/tags`, `/api/version`), vision and cloud-model flags.

use std::io::{ErrorKind, Read};
use std::time::Duration;

use br_contracts::{AiDefaults, is_loopback_endpoint};
use serde::Serialize;
use serde_json::Value;

use crate::ai::provider_http::{ChatFailure, HttpRequest, HttpTransport, ProviderHttp, TransportError};
use crate::cancel::CancelToken;

pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_BODY: usize = 1 << 20;
const MAX_MODELS: usize = 200;
// PRIVACY: the owner that these engines write for the models they run themselves. A proxy such as LiteLLM writes "openai" for every model.
const LOCAL_ENGINES: [&str; 4] = ["llamacpp", "vllm", "koboldcpp", "tabbyAPI"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalModel {
    pub id: String,
    pub vision: bool,
    pub leaves_pc: bool,
    pub runs_here: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalProbe {
    pub endpoint: String,
    pub api: String,
    pub server: String,
    pub version: String,
    pub models: Vec<LocalModel>,
}

impl LocalProbe {
    pub fn listed(&self, model: &str) -> Option<&LocalModel> {
        AiDefaults::listed_model(&self.server, self.models.iter().map(|m| m.id.as_str()), model).map(|i| &self.models[i])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    NotLoopback,
    NotRunning,
    Timeout,
    Cancelled,
    NoApi,
    NeedsKey,
}

impl ProbeError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::NotLoopback => "Local AI only connects to 127.0.0.1, ::1 or localhost.",
            Self::NotRunning => "No server answered on that port. Start your local AI server, then try again.",
            Self::Timeout => "The local server did not answer in time. Check that it has finished starting.",
            Self::Cancelled => "Cancelled",
            Self::NoApi => "Something answered on that port, but not an OpenAI-compatible or Ollama API. Check the port.",
            Self::NeedsKey => "The local server wants an API key. Enter it under AI Features, then try again.",
        }
    }
}

pub fn endpoint_for_port(port: u16) -> String {
    format!("http://127.0.0.1:{port}/v1")
}

pub fn base_of(endpoint: &str) -> String {
    let e = endpoint.trim().trim_end_matches('/');
    e.strip_suffix("/v1").unwrap_or(e).to_string()
}

pub fn leaves_pc(model: &str, owned_by: &str) -> bool {
    AiDefaults::local_model_leaves_pc(model, owned_by)
}

pub fn name_says_vision(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    [
        "llava", "bakllava", "vision", "-vl", "_vl", "vl-", "qwen2.5vl", "qwen3vl", "minicpm-v",
        "moondream", "gemma3", "pixtral", "llama4", "mllama", "granite3.2-vision", "internvl",
        "smolvlm", "idefics",
    ]
    .iter()
    .any(|k| m.contains(k))
}

fn caps_say_vision(v: &Value) -> Option<bool> {
    let caps = v.get("capabilities").and_then(Value::as_array)?;
    Some(caps.iter().filter_map(Value::as_str).any(|c| c.eq_ignore_ascii_case("vision") || c.eq_ignore_ascii_case("image")))
}

pub fn parse_openai_models(body: &str) -> Option<Vec<LocalModel>> {
    let v: Value = serde_json::from_str(body).ok()?;
    let data = v.get("data").and_then(Value::as_array)?;
    let mut out = Vec::new();
    for m in data.iter().take(MAX_MODELS) {
        let Some(id) = m.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let owned = m.get("owned_by").and_then(Value::as_str).unwrap_or("");
        let typ = m.get("type").and_then(Value::as_str).unwrap_or("");
        let vision = caps_say_vision(m).unwrap_or(false)
            || typ.eq_ignore_ascii_case("vlm")
            || name_says_vision(id);
        out.push(LocalModel {
            id: id.to_string(),
            vision,
            leaves_pc: leaves_pc(id, owned),
            runs_here: !leaves_pc(id, owned) && LOCAL_ENGINES.contains(&owned),
        });
    }
    Some(out)
}

pub fn parse_ollama_tags(body: &str) -> Option<Vec<LocalModel>> {
    let v: Value = serde_json::from_str(body).ok()?;
    let list = v.get("models").and_then(Value::as_array)?;
    let mut out = Vec::new();
    for m in list.iter().take(MAX_MODELS) {
        let Some(id) = m
            .get("name")
            .or_else(|| m.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let families = m
            .pointer("/details/families")
            .and_then(Value::as_array)
            .map(|f| f.iter().filter_map(Value::as_str).any(|x| x == "clip" || x == "mllama"))
            .unwrap_or(false);
        let remote = m.get("remote_host").and_then(Value::as_str).is_some_and(|h| !h.is_empty());
        out.push(LocalModel {
            id: id.to_string(),
            vision: caps_say_vision(m).unwrap_or(false) || families || name_says_vision(id),
            leaves_pc: remote || leaves_pc(id, ""),
            runs_here: !remote && !leaves_pc(id, ""),
        });
    }
    Some(out)
}

fn server_from_headers(headers: &[(String, String)]) -> String {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("server"))
        .map(|(_, v)| v.chars().take(64).collect())
        .unwrap_or_default()
}

type ProbeResponse = (u16, Vec<(String, String)>, String);

fn read_probe_body(body: Box<dyn Read + Send>, ct: &CancelToken) -> Result<String, ProbeError> {
    match ProviderHttp::read_capped_cancelable(body, MAX_BODY, PROBE_TIMEOUT, ct) {
        Ok(s) => Ok(s),
        Err(_) if ct.is_cancelled() => Err(ProbeError::Cancelled),
        Err(e) if e.kind() == ErrorKind::TimedOut => Err(ProbeError::Timeout),
        Err(_) => Ok(String::new()),
    }
}

fn get(
    transport: &dyn HttpTransport,
    url: &str,
    ct: &CancelToken,
) -> Result<ProbeResponse, ProbeError> {
    let req = HttpRequest {
        method: "GET".to_string(),
        url: url.to_string(),
        headers: Vec::new(),
        body: Vec::new(),
        content_type: None,
    };
    let resp = match transport.send(req, PROBE_TIMEOUT, ct) {
        Ok(r) => r,
        Err(TransportError::Offline(_)) => return Err(ProbeError::NotRunning),
        Err(TransportError::Timeout) => return Err(ProbeError::Timeout),
        Err(TransportError::Cancelled) => return Err(ProbeError::Cancelled),
    };
    let body = read_probe_body(resp.body, ct)?;
    Ok((resp.status, resp.headers, body))
}

pub fn probe(
    transport: &dyn HttpTransport,
    endpoint: &str,
    api_key: Option<&str>,
    ct: &CancelToken,
) -> Result<LocalProbe, ProbeError> {
    let endpoint = if endpoint.trim().is_empty() {
        AiDefaults::endpoint(AiDefaults::LOCAL).to_string()
    } else {
        endpoint.trim().trim_end_matches('/').to_string()
    };
    if !is_loopback_endpoint(&endpoint) || !ProviderHttp::is_loopback(&endpoint) {
        return Err(ProbeError::NotLoopback);
    }
    let base = base_of(&endpoint);
    let v1 = format!("{base}/v1");
    let mut req_models = HttpRequest {
        method: "GET".to_string(),
        url: format!("{v1}/models"),
        headers: Vec::new(),
        body: Vec::new(),
        content_type: None,
    };
    if let Some(k) = api_key.filter(|k| !k.is_empty()) {
        req_models.headers.push(("Authorization".to_string(), format!("Bearer {k}")));
    }
    let openai = match transport.send(req_models, PROBE_TIMEOUT, ct) {
        Ok(r) => {
            let body = read_probe_body(r.body, ct)?;
            Some((r.status, r.headers, body))
        }
        Err(TransportError::Offline(_)) => return Err(ProbeError::NotRunning),
        Err(TransportError::Timeout) => return Err(ProbeError::Timeout),
        Err(TransportError::Cancelled) => return Err(ProbeError::Cancelled),
    };
    let mut server = String::new();
    let mut version = String::new();
    if let Ok((200, _, body)) = get(transport, &format!("{base}/api/version"), ct)
        && let Ok(v) = serde_json::from_str::<Value>(&body)
        && let Some(ver) = v.get("version").and_then(Value::as_str)
    {
        server = "Ollama".to_string();
        version = ver.chars().take(32).collect();
    }
    let ollama = !server.is_empty();
    let needs_key = matches!(openai, Some((401 | 403, _, _)));
    if let Some((status, headers, body)) = openai
        && (200..300).contains(&status)
        && let Some(mut models) = parse_openai_models(&body)
    {
        if ollama {
            let tags = match get(transport, &format!("{base}/api/tags"), ct) {
                Ok((200, _, body)) => parse_ollama_tags(&body).unwrap_or_default(),
                Err(ProbeError::Cancelled) => return Err(ProbeError::Cancelled),
                _ => Vec::new(),
            };
            for m in &mut models {
                let tag = tags.iter().find(|t| t.id == m.id);
                m.leaves_pc |= tag.is_some_and(|t| t.leaves_pc);
                m.runs_here = !m.leaves_pc && tag.is_some_and(|t| t.runs_here);
            }
        }
        if server.is_empty() {
            server = server_from_headers(&headers);
        }
        return Ok(LocalProbe {
            endpoint: v1,
            api: "openai".to_string(),
            server,
            version,
            models,
        });
    }
    match get(transport, &format!("{base}/api/tags"), ct)? {
        (200, headers, body) => match parse_ollama_tags(&body) {
            Some(mut models) => {
                if !ollama {
                    models.iter_mut().for_each(|m| m.runs_here = false);
                }
                if server.is_empty() {
                    server = server_from_headers(&headers);
                }
                Ok(LocalProbe {
                    endpoint: v1,
                    api: "ollama".to_string(),
                    server: if server.is_empty() { "Ollama".to_string() } else { server },
                    version,
                    models,
                })
            }
            None if needs_key => Err(ProbeError::NeedsKey),
            None => Err(ProbeError::NoApi),
        },
        _ if needs_key => Err(ProbeError::NeedsKey),
        _ => Err(ProbeError::NoApi),
    }
}

pub fn detect(transport: &dyn HttpTransport, ct: &CancelToken) -> Vec<(u16, &'static str, Result<LocalProbe, ProbeError>)> {
    AiDefaults::LOCAL_PORTS
        .iter()
        .map(|&(port, name)| (port, name, probe(transport, &endpoint_for_port(port), None, ct)))
        .collect()
}

pub const FAILURES_BEFORE_ALERT: u32 = 3;

pub fn server_failure(code: &str) -> bool {
    matches!(code, "offline" | "timeout" | "model" | "overloaded" | "server" | "bad_request" | "empty")
}

pub fn plain_failure(f: ChatFailure, endpoint: &str, model: &str) -> ChatFailure {
    let model = if model.trim().is_empty() { "(none picked)" } else { model.trim() };
    let text = match f.code.as_str() {
        "offline" => format!(
            "The local AI server is not running at {}. Start it (for example Ollama or LM Studio), then try again.",
            base_of(endpoint)
        ),
        "timeout" => "The local AI server did not answer in time. A large model may still be loading: wait a moment and try again, or pick a smaller model.".to_string(),
        "model" => format!(
            "The model '{model}' is not loaded on your local AI server. Load or pull it in the server, or pick another model in Settings > AI Features."
        ),
        "context" => "The request is too long for the context size of your local model. Start a new chat, ask a shorter question, or raise the context length in your local server.".to_string(),
        "overloaded" => "The local AI server is busy or still loading the model. Try again in a moment.".to_string(),
        "auth" | "forbidden" => "The local AI server wants an API key. Save it under Settings > AI Features, then try again.".to_string(),
        "server" => "The local AI server had an error. Check its window or log, then try again.".to_string(),
        _ => return f,
    };
    ChatFailure::new(f.code, text, f.retry_at)
}
