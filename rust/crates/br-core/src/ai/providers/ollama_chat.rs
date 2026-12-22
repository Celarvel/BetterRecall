// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ollama native `/api/chat` NDJSON streaming chat provider, used for Local AI servers without `/v1`.

use std::io::{ErrorKind, Read};

use br_contracts::{AiDefaults, dotnet_base64};
use serde_json::{Map, Value, json};

use crate::ai::chat_provider::{ChatProvider, ChatRequest, ProviderTurn, ToolCall, ToolOutput};
use crate::ai::local_ai::base_of;
use crate::ai::provider_http::{HttpRequest, ProviderStreamError};
use crate::ai::providers::sse_reader::SseReadError;
use crate::cancel::CancelToken;

pub struct OllamaChat;

const MAX_LINE: usize = 4 << 20;

impl ChatProvider for OllamaChat {
    fn name(&self) -> &'static str {
        AiDefaults::LOCAL
    }

    fn build_request(&self, request: &ChatRequest) -> HttpRequest {
        let url = format!("{}/api/chat", base_of(&request.endpoint));
        let mut messages = Vec::with_capacity(request.transcript.len() + 1);
        messages.push(json!({ "role": "system", "content": request.system }));
        messages.extend(request.transcript.iter().cloned());
        let root = json!({
            "model": request.model,
            "stream": true,
            "messages": messages,
            "options": { "num_predict": request.max_tokens },
            "tools": request.all_tools().map(|t| json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": Value::Object(t.parameters.clone())
                }
            })).collect::<Vec<_>>()
        });
        let mut req = HttpRequest::post_json(url, root.to_string().into_bytes());
        if let Some(ref k) = request.api_key
            && !k.is_empty()
        {
            req.headers.push(("Authorization".to_string(), format!("Bearer {k}")));
        }
        req
    }

    fn read_stream(
        &self,
        body: &mut dyn Read,
        on_text: &mut dyn FnMut(&str),
        ct: &CancelToken,
    ) -> Result<ProviderTurn, SseReadError> {
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut eof = false;
        let mut text = String::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut raw_calls: Vec<Value> = Vec::new();
        let mut input_tokens = 0i64;
        let mut output_tokens = 0i64;
        let mut stop_reason = String::new();
        loop {
            if ct.is_cancelled() {
                return Err(SseReadError::Cancelled);
            }
            let line = match buf.iter().position(|&b| b == b'\n') {
                Some(at) => {
                    let l: Vec<u8> = buf.drain(..=at).collect();
                    l
                }
                None if eof => {
                    if buf.is_empty() {
                        break;
                    }
                    std::mem::take(&mut buf)
                }
                None => {
                    if buf.len() > MAX_LINE {
                        return Err(SseReadError::Stream(ProviderStreamError::new("too_large", "The reply was too large.")));
                    }
                    match body.read(&mut chunk) {
                        Ok(0) => eof = true,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        Err(e) if e.kind() == ErrorKind::Interrupted || ct.is_cancelled() => {
                            return Err(SseReadError::Cancelled);
                        }
                        Err(e) if e.kind() == ErrorKind::TimedOut => return Err(SseReadError::IdleTimeout),
                        Err(e) => return Err(SseReadError::Io(e)),
                    }
                    continue;
                }
            };
            let line = String::from_utf8_lossy(&line);
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(t) else {
                return Err(SseReadError::InvalidData("bad NDJSON line".to_string()));
            };
            if let Some(err) = v.get("error").and_then(Value::as_str) {
                return Err(SseReadError::Stream(ProviderStreamError::new("api_error", err)));
            }
            if let Some(msg) = v.get("message") {
                if let Some(c) = msg.get("content").and_then(Value::as_str)
                    && !c.is_empty()
                {
                    text.push_str(c);
                    on_text(c);
                }
                if let Some(list) = msg.get("tool_calls").and_then(Value::as_array) {
                    for tc in list {
                        let f = tc.get("function").cloned().unwrap_or(Value::Null);
                        let name = f.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                        let args = match f.get("arguments") {
                            Some(Value::Object(m)) => m.clone(),
                            Some(Value::String(s)) => serde_json::from_str::<Map<String, Value>>(s).unwrap_or_default(),
                            _ => Map::new(),
                        };
                        calls.push(ToolCall {
                            id: format!("call_{}", calls.len() + 1),
                            name,
                            args,
                        });
                        raw_calls.push(tc.clone());
                    }
                }
            }
            if v.get("done").and_then(Value::as_bool) == Some(true) {
                input_tokens = v.get("prompt_eval_count").and_then(Value::as_i64).unwrap_or(0);
                output_tokens = v.get("eval_count").and_then(Value::as_i64).unwrap_or(0);
                stop_reason = match v.get("done_reason").and_then(Value::as_str) {
                    Some("length") => "max_tokens",
                    Some(r) => r,
                    None => "stop",
                }
                .to_string();
                break;
            }
        }
        if !calls.is_empty() {
            stop_reason = "tool_calls".to_string();
        }
        let mut assistant = json!({ "role": "assistant", "content": text });
        if !raw_calls.is_empty() {
            assistant["tool_calls"] = Value::Array(raw_calls);
        }
        Ok(ProviderTurn {
            assistant,
            text,
            calls,
            input_tokens,
            output_tokens,
            stop_reason,
        })
    }

    fn append_user(&self, transcript: &mut Vec<Value>, text: &str) {
        transcript.push(json!({ "role": "user", "content": text }));
    }

    fn append_assistant(&self, transcript: &mut Vec<Value>, turn: &ProviderTurn) {
        transcript.push(turn.assistant.clone());
    }

    fn append_tool_results(&self, transcript: &mut Vec<Value>, results: &[ToolOutput]) {
        for r in results {
            transcript.push(json!({ "role": "tool", "tool_name": r.name, "content": r.text }));
        }
        let images: Vec<String> = results
            .iter()
            .flat_map(|r| r.images.iter().map(|i| dotnet_base64::encode(&i.bytes)))
            .collect();
        if !images.is_empty() {
            transcript.push(json!({
                "role": "user",
                "content": "Images for the search results above (redacted).",
                "images": images
            }));
        }
    }
}
