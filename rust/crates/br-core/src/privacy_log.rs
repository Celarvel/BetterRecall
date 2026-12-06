// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Append-only hash-chained privacy trail (`logs\privacy.log`).
//!
//! Written regardless of `log.level` on every privacy-weakening change, out-of-app restore, and
//! consent. Each line includes `prev=<sha256 hex of previous line>` so edits or deleted lines in
//! the middle are detectable.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use br_contracts::DataPaths;
use br_contracts::json::utc_timestamp;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

/// `prev=` value for the first line of a new `privacy.log`.
pub const GENESIS_PREV: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

static WRITE_GATE: Mutex<()> = Mutex::new(());

/// Error reported by [`verify_chain`] / [`verify_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivacyLogError {
    Io(String),
    MissingPrev {
        line: usize,
    },
    BrokenChain {
        line: usize,
        expected: String,
        found: String,
    },
}

impl std::fmt::Display for PrivacyLogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::MissingPrev { line } => write!(f, "line {line}: missing prev= hash"),
            Self::BrokenChain {
                line,
                expected,
                found,
            } => write!(f, "line {line}: expected prev={expected}, found prev={found}"),
        }
    }
}

/// Appends one hash-chained entry to `<home>\logs\privacy.log`.
pub fn append(
    home: &Path,
    now: DateTime<Utc>,
    event: &str,
    keys: &[&str],
) -> std::io::Result<String> {
    let path = DataPaths::privacy_log_file(home);
    append_to_path(&path, now, event, keys)
}

/// Appends one hash-chained entry to `path` (creating parent directories if needed).
pub fn append_to_path(
    path: &Path,
    now: DateTime<Utc>,
    event: &str,
    keys: &[&str],
) -> std::io::Result<String> {
    let _g = WRITE_GATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let prev = match fs::read_to_string(path) {
        Ok(content) => content
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(|l| sha256_hex(l.trim_end_matches('\r').as_bytes()))
            .unwrap_or_else(|| GENESIS_PREV.to_string()),
        Err(_) => GENESIS_PREV.to_string(),
    };
    let clean_event = sanitize_field(event);
    let keys_str = if keys.is_empty() {
        "-".to_string()
    } else {
        keys.iter()
            .map(|k| sanitize_field(k))
            .collect::<Vec<_>>()
            .join(",")
    };
    let ts = utc_timestamp::format_utc(&now);
    let line = format!("{ts} event={clean_event} keys={keys_str} prev={prev}");
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(line.as_bytes())?;
    f.write_all(b"\r\n")?;
    f.sync_data()?;
    Ok(line)
}

/// Verifies the SHA-256 chain of `privacy.log` content. Returns the number of verified lines.
pub fn verify_chain(content: &str) -> Result<usize, PrivacyLogError> {
    let mut expected_prev = GENESIS_PREV.to_string();
    let mut count = 0usize;
    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        count += 1;
        let Some((_, found)) = line.rsplit_once(" prev=") else {
            return Err(PrivacyLogError::MissingPrev { line: count });
        };
        if found != expected_prev {
            return Err(PrivacyLogError::BrokenChain {
                line: count,
                expected: expected_prev,
                found: found.to_string(),
            });
        }
        expected_prev = sha256_hex(line.as_bytes());
    }
    Ok(count)
}

/// Reads and verifies `path`.
pub fn verify_file(path: &Path) -> Result<usize, PrivacyLogError> {
    let content = fs::read_to_string(path).map_err(|e| PrivacyLogError::Io(e.to_string()))?;
    verify_chain(&content)
}

fn sanitize_field(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_whitespace() || c.is_control() { '_' } else { c })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for &b in &digest {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log(tag: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        p.push(format!("br_privlog_{tag}_{}_{n}.log", std::process::id()));
        p
    }

    #[test]
    fn intact_chain_verifies_ok() {
        let path = temp_log("ok");
        let t0 = DateTime::parse_from_rfc3339("2026-12-05T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let t1 = t0 + chrono::Duration::seconds(10);
        let t2 = t0 + chrono::Duration::seconds(20);

        append_to_path(&path, t0, "consent", &[]).unwrap();
        append_to_path(
            &path,
            t1,
            "settings_weakened",
            &["security.excludeOwnWindows", "log.level"],
        )
        .unwrap();
        append_to_path(
            &path,
            t2,
            "settings_restored",
            &["security.excludeOwnWindows"],
        )
        .unwrap();

        assert_eq!(verify_file(&path), Ok(3));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn edited_middle_line_detected() {
        let path = temp_log("edit");
        let t0 = DateTime::parse_from_rfc3339("2026-12-05T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let t1 = t0 + chrono::Duration::seconds(10);
        let t2 = t0 + chrono::Duration::seconds(20);

        append_to_path(&path, t0, "consent", &[]).unwrap();
        append_to_path(&path, t1, "settings_weakened", &["log.level"]).unwrap();
        append_to_path(&path, t2, "settings_restored", &["log.level"]).unwrap();

        let original = fs::read_to_string(&path).unwrap();
        let tampered = original.replace("keys=log.level", "keys=none");
        let err = verify_chain(&tampered).unwrap_err();
        assert!(matches!(err, PrivacyLogError::BrokenChain { line: 3, .. }));

        // Deleting the middle line is also detected on line 2.
        let lines: Vec<&str> = original.lines().collect();
        let deleted_mid = format!("{}\r\n{}\r\n", lines[0], lines[2]);
        let err2 = verify_chain(&deleted_mid).unwrap_err();
        assert!(matches!(err2, PrivacyLogError::BrokenChain { line: 2, .. }));

        let _ = fs::remove_file(&path);
    }
}
