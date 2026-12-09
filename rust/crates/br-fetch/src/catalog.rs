// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Pinned Hugging Face model catalog embedded from `models-catalog.json`.

use std::collections::HashSet;
use std::path::{Component as PathComponent, Path};

use serde::{Deserialize, Serialize};

use crate::error::FetchError;

const EMBEDDED_CATALOG_JSON: &str = include_str!("../models-catalog.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelSet {
    Full,
    Minimal,
    Lite,
}

impl ModelSet {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Minimal => "minimal",
            Self::Lite => "lite",
        }
    }
}

pub const LITE_EMBEDDER: &str = "embeddinggemma-2-lite";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    pub repo: String,
    pub revision: String,
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    pub components: Vec<Component>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    pub id: String,
    pub sets: Vec<String>,
    pub bytes: u64,
    pub files: Vec<CatalogFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<crate::selection::Backend>,
}

impl Catalog {
    pub fn embedded() -> Result<Self, FetchError> {
        Self::from_json(EMBEDDED_CATALOG_JSON)
    }

    pub fn from_json(raw: &str) -> Result<Self, FetchError> {
        let catalog: Self = serde_json::from_str(raw)
            .map_err(|e| FetchError::Catalog(format!("failed to parse catalog JSON: {e}")))?;
        catalog.validate()?;
        Ok(catalog)
    }

    pub fn validate(&self) -> Result<(), FetchError> {
        if self.repo.is_empty()
            || self.repo.contains("..")
            || self.repo.chars().any(char::is_whitespace)
            || !self.repo.contains('/')
        {
            return Err(FetchError::Catalog(format!(
                "invalid repo '{}'",
                self.repo
            )));
        }

        if self.revision.len() != 40 || !self.revision.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FetchError::Catalog(format!(
                "revision '{}' must be 40 hex characters",
                self.revision
            )));
        }

        let expected_base = format!(
            "https://huggingface.co/{}/resolve/{}/",
            self.repo, self.revision
        );
        if self.base_url != expected_base {
            return Err(FetchError::Catalog(format!(
                "baseUrl '{}' does not match expected '{expected_base}'",
                self.base_url
            )));
        }

        let mut seen_ids = HashSet::new();
        for comp in &self.components {
            validate_component_id(&comp.id)?;
            if !seen_ids.insert(comp.id.as_str()) {
                return Err(FetchError::Catalog(format!(
                    "duplicate component id '{}'",
                    comp.id
                )));
            }

            let mut has_manifest = false;
            let mut seen_paths = HashSet::new();
            for file in &comp.files {
                validate_rel_path(&file.path)?;
                if !seen_paths.insert(file.path.as_str()) {
                    return Err(FetchError::Catalog(format!(
                        "duplicate file path '{}' in component '{}'",
                        file.path, comp.id
                    )));
                }
                if !is_sha256_lower_hex(&file.sha256) {
                    return Err(FetchError::Catalog(format!(
                        "invalid sha256 '{}' for {}/{}",
                        file.sha256, comp.id, file.path
                    )));
                }
                if file.path == "manifest.json" {
                    has_manifest = true;
                }
            }

            if !has_manifest {
                return Err(FetchError::Catalog(format!(
                    "component '{}' is missing manifest.json",
                    comp.id
                )));
            }
        }

        Ok(())
    }

    pub fn components_for(&self, mode: ModelSet) -> Vec<&Component> {
        let target = mode.as_str();
        self.components
            .iter()
            .filter(|c| c.sets.iter().any(|s| s == target))
            .collect()
    }

    pub fn bytes_for(&self, mode: ModelSet) -> u64 {
        self.components_for(mode)
            .into_iter()
            .fold(0u64, |acc, c| acc.saturating_add(c.bytes))
    }

    pub fn component(&self, id: &str) -> Option<&Component> {
        self.components.iter().find(|c| c.id == id)
    }

    pub fn with_base_url_for_test(mut self, url: impl Into<String>) -> Self {
        let mut s = url.into();
        if !s.ends_with('/') {
            s.push('/');
        }
        self.base_url = s;
        self
    }

    pub fn file_url(&self, component_id: &str, file_path: &str) -> String {
        join_base_url(&self.base_url, component_id, file_path)
    }
}

pub(crate) fn join_base_url(base_url: &str, component_id: &str, file_path: &str) -> String {
    if base_url.ends_with('/') {
        format!("{base_url}{component_id}/{file_path}")
    } else {
        format!("{base_url}/{component_id}/{file_path}")
    }
}

pub(crate) fn validate_component_id(id: &str) -> Result<(), FetchError> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains(':')
        || id.contains('\0')
    {
        return Err(FetchError::Catalog(format!("invalid component id '{id}'")));
    }
    let mut comps = Path::new(id).components();
    match (comps.next(), comps.next()) {
        (Some(PathComponent::Normal(_)), None) => Ok(()),
        _ => Err(FetchError::Catalog(format!("invalid component id '{id}'"))),
    }
}

pub(crate) fn validate_rel_path(path: &str) -> Result<(), FetchError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path.contains('\0')
    {
        return Err(FetchError::Catalog(format!("invalid catalog path '{path}'")));
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(FetchError::Catalog(format!("invalid catalog path '{path}'")));
        }
    }
    let p = Path::new(path);
    if p.is_absolute() {
        return Err(FetchError::Catalog(format!("invalid catalog path '{path}'")));
    }
    let mut count = 0usize;
    for comp in p.components() {
        if !matches!(comp, PathComponent::Normal(_)) {
            return Err(FetchError::Catalog(format!("invalid catalog path '{path}'")));
        }
        count += 1;
    }
    if count == 0 {
        return Err(FetchError::Catalog(format!("invalid catalog path '{path}'")));
    }
    Ok(())
}

pub(crate) fn is_sha256_lower_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
