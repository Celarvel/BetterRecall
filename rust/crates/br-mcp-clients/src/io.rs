// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! File I/O helpers: UTF-8 BOM and CRLF/LF preservation, backup creation, and atomic replacement.

use std::fs;
use std::path::{Path, PathBuf};

use br_contracts::atomic_file::{RETRIES, temp_path, write_with};

use crate::ClientError;

const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FileStyle {
    pub has_bom: bool,
    pub crlf: bool,
}

pub(crate) struct TextFile {
    pub body: String,
    pub style: FileStyle,
    pub raw: Vec<u8>,
}

pub(crate) fn backup_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".bak-betterrecall");
    PathBuf::from(os)
}

pub(crate) fn read_text_file(path: &Path) -> Result<Option<TextFile>, ClientError> {
    let raw = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ClientError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let (has_bom, slice) = if let Some(rest) = raw.strip_prefix(UTF8_BOM) {
        (true, rest)
    } else {
        (false, raw.as_slice())
    };

    let text = std::str::from_utf8(slice).map_err(|e| ClientError::Malformed {
        path: path.to_path_buf(),
        detail: format!("file is not valid UTF-8: {e}"),
    })?;

    let crlf = text.contains("\r\n");
    Ok(Some(TextFile {
        body: text.to_string(),
        style: FileStyle { has_bom, crlf },
        raw,
    }))
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

#[derive(Debug, Default)]
pub(crate) struct BackupNote {
    pub written: Option<PathBuf>,
    pub kept: Option<PathBuf>,
}

pub(crate) fn write_text_file(
    path: &Path,
    body: &str,
    style: FileStyle,
    read: Option<&[u8]>,
) -> Result<BackupNote, ClientError> {
    let existed = read.is_some();
    let target = if existed {
        fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };

    let parent = target.parent().ok_or_else(|| ClientError::Io {
        path: strip_verbatim_prefix(target.clone()),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "config path has no parent directory",
        ),
    })?;

    fs::create_dir_all(parent).map_err(|source| ClientError::Io {
        path: strip_verbatim_prefix(parent.to_path_buf()),
        source,
    })?;

    let mut backup = BackupNote::default();
    if existed {
        let bak = backup_path(&target);
        if fs::symlink_metadata(&bak).is_err() {
            fs::copy(&target, &bak).map_err(|source| ClientError::Io {
                path: strip_verbatim_prefix(bak.clone()),
                source,
            })?;
            backup.written = Some(strip_verbatim_prefix(bak));
        } else {
            backup.kept = Some(strip_verbatim_prefix(bak));
        }
    }

    let made = backup.written.clone();
    let undo = |e: ClientError| {
        if let Some(bak) = &made {
            let _ = fs::remove_file(bak);
        }
        e
    };

    let normalized = normalize_newlines(body, style.crlf);
    let mut bytes = Vec::with_capacity(normalized.len() + if style.has_bom { 3 } else { 0 });
    if style.has_bom {
        bytes.extend_from_slice(UTF8_BOM);
    }
    bytes.extend_from_slice(normalized.as_bytes());

    let publish = |tmp: &Path, path: &Path| {
        let now = match fs::read(path) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if now.as_deref() != read {
            return Err(std::io::Error::other("another program changed the file, try again"));
        }
        fs::rename(tmp, path)
    };
    write_with(&target, &temp_path(&target), &bytes, true, RETRIES, publish).map_err(|source| {
        undo(ClientError::Io {
            path: strip_verbatim_prefix(target.clone()),
            source,
        })
    })?;

    Ok(backup)
}

fn normalize_newlines(text: &str, crlf: bool) -> String {
    if crlf {
        let lf_only = text.replace("\r\n", "\n");
        lf_only.replace('\n', "\r\n")
    } else {
        text.replace("\r\n", "\n")
    }
}
