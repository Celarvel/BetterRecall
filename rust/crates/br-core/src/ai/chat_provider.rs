// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Chat provider trait and wire-format DTOs (`ChatProvider.cs`).

use std::io::Read;

use serde_json::{Map, Value};

use crate::ai::cloud_describer::OutgoingImage;
use crate::ai::provider_http::HttpRequest;
use crate::ai::providers::sse_reader::SseReadError;
use crate::cancel::CancelToken;

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Map<String, Value>,
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<String>,
    pub system: String,
    pub transcript: Vec<Value>,
    pub tool: ToolSpec,
    pub extra_tools: Vec<ToolSpec>,
    pub max_tokens: i32,
}

impl ChatRequest {
    pub fn all_tools(&self) -> impl Iterator<Item = &ToolSpec> {
        std::iter::once(&self.tool).chain(self.extra_tools.iter())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Map<String, Value>,
}

#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub call_id: String,
    pub name: String,
    pub text: String,
    pub images: Vec<OutgoingImage>,
}

#[derive(Debug, Clone)]
pub struct ProviderTurn {
    pub assistant: Value,
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub stop_reason: String,
}

pub trait ChatProvider: Send + Sync {
    fn name(&self) -> &'static str;

    fn build_request(&self, request: &ChatRequest) -> HttpRequest;

    fn read_stream(
        &self,
        body: &mut dyn Read,
        on_text: &mut dyn FnMut(&str),
        ct: &CancelToken,
    ) -> Result<ProviderTurn, SseReadError>;

    fn append_user(&self, transcript: &mut Vec<Value>, text: &str);
    fn append_assistant(&self, transcript: &mut Vec<Value>, turn: &ProviderTurn);
    fn append_tool_results(&self, transcript: &mut Vec<Value>, results: &[ToolOutput]);
}
