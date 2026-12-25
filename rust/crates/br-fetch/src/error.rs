// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Error types for `br-fetch`.

use std::io;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("no internet connection")]
    Offline,

    #[error("HTTP {status} for {url}")]
    Http { status: u16, url: String },

    #[error("verification failed for {}", path.display())]
    Verify { path: PathBuf },

    #[error("not enough disk space: need {needed} bytes, only {available} bytes available")]
    NotEnoughSpace { needed: u64, available: u64 },

    #[error("download cancelled")]
    Cancelled,

    #[error("Another download is writing this file.")]
    InUse,

    #[error("{} is open in another program", path.display())]
    FileOpen { path: PathBuf },

    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },

    #[error("invalid model catalog: {0}")]
    Catalog(String),
}

impl FetchError {
    pub fn may_pass(&self) -> bool {
        match self {
            Self::Offline | Self::InUse | Self::FileOpen { .. } | Self::Io { .. } | Self::NotEnoughSpace { .. } => true,
            Self::Http { status, .. } => matches!(status, 408 | 429 | 500..),
            Self::Verify { .. } | Self::Cancelled | Self::Catalog(_) => false,
        }
    }

    pub(crate) fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}
