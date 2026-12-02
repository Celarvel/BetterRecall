// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Ignored findings, stored with the value fingerprint they were given for.
//!
//! A finding is ignored only while its check id and value fingerprint both match an entry, so a
//! changed value (a new debugger, another Winlogon shell) shows up again on its own.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::model::{Finding, Outcome, Report};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IgnoreEntry {
    pub check: String,
    pub fingerprint: String,
}

#[derive(Serialize, Deserialize)]
struct IgnoreFile {
    version: u32,
    ignored: Vec<IgnoreEntry>,
}

/// Set of ignored `(check id, value fingerprint)` pairs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IgnoreList {
    entries: BTreeSet<IgnoreEntry>,
}

impl IgnoreList {
    const VERSION: u32 = 1;

    /// Loads `path`; a missing or damaged file is an empty list (nothing ignored).
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        match serde_json::from_slice::<IgnoreFile>(&bytes) {
            Ok(f) if f.version == Self::VERSION => Self {
                entries: f
                    .ignored
                    .into_iter()
                    .filter(|e| valid_entry(&e.check, &e.fingerprint))
                    .collect(),
            },
            _ => Self::default(),
        }
    }

    /// Writes the list through a temporary file and a rename.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let body = serde_json::to_vec_pretty(&IgnoreFile {
            version: Self::VERSION,
            ignored: self.entries.iter().cloned().collect(),
        })
        .map_err(io::Error::other)?;
        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(".tmp");
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&body)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn contains(&self, check: &str, fingerprint: &str) -> bool {
        self.entries.contains(&IgnoreEntry {
            check: check.to_string(),
            fingerprint: fingerprint.to_ascii_lowercase(),
        })
    }

    pub fn is_ignored(&self, f: &Finding) -> bool {
        self.contains(f.check.as_str(), &f.value_fingerprint)
    }

    /// Adds an entry; `false` when the ids are not well formed.
    pub fn add(&mut self, check: &str, fingerprint: &str) -> bool {
        if !valid_entry(check, fingerprint) {
            return false;
        }
        self.entries.insert(IgnoreEntry {
            check: check.to_string(),
            fingerprint: fingerprint.to_ascii_lowercase(),
        });
        true
    }

    /// Removes an entry; `true` when it was present.
    pub fn remove(&mut self, check: &str, fingerprint: &str) -> bool {
        self.entries.remove(&IgnoreEntry {
            check: check.to_string(),
            fingerprint: fingerprint.to_ascii_lowercase(),
        })
    }

    /// Ignores every finding in `report` ("Ignore all"); returns how many were added.
    pub fn add_all(&mut self, report: &Report) -> usize {
        let mut n = 0;
        for f in findings(report) {
            if self.add(f.check.as_str(), &f.value_fingerprint) {
                n += 1;
            }
        }
        n
    }

    /// Drops entries whose finding no longer appears in a full report, so the file does not grow.
    pub fn prune_to(&mut self, report: &Report) {
        let live: BTreeSet<(String, String)> = findings(report)
            .map(|f| (f.check.as_str().to_string(), f.value_fingerprint.clone()))
            .collect();
        let checked: BTreeSet<&str> = report
            .results
            .iter()
            .filter(|r| match &r.outcome {
                Outcome::NotChecked(_) => false,
                // Sweep 10 L19 (recheck): a check that could not read everything is not pruned.
                Outcome::Findings(f) => !f
                    .iter()
                    .any(|f| f.value_fingerprint == crate::checks::READ_ERROR_FINGERPRINT),
                _ => true,
            })
            .map(|r| r.check.as_str())
            .collect();
        self.entries.retain(|e| {
            !checked.contains(e.check.as_str())
                || live.contains(&(e.check.clone(), e.fingerprint.clone()))
        });
    }

    pub fn entries(&self) -> impl Iterator<Item = &IgnoreEntry> {
        self.entries.iter()
    }
}

/// Every finding in a report, in table order.
pub fn findings(report: &Report) -> impl Iterator<Item = &Finding> {
    report.results.iter().flat_map(|r| match &r.outcome {
        Outcome::Findings(v) => v.as_slice(),
        _ => &[],
    })
}

fn valid_entry(check: &str, fingerprint: &str) -> bool {
    check.parse::<crate::model::CheckId>().is_ok()
        && fingerprint.len() == 64
        && fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
}
