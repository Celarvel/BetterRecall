// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! When a bypass was last ended, kept apart from settings.json so that an end counts even when that file cannot be saved.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Mutex;

use br_contracts::DataPaths;
use br_contracts::bypass::{BypassFeature, BypassTerms};

use crate::log::Log;
use crate::store::EncryptedStore;

pub const BYPASS_ENDED_META: &str = "bypass_ended";

// PRIVACY: bypass of single AI Ask chats; what ends every bypass is noted under this name too.
pub(crate) const CHATS: &str = "chats";

pub(crate) type Ends = BTreeMap<String, i64>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Saved {
    History,
    File,
    No,
}

static ENDS_WRITE: Mutex<()> = Mutex::new(());

pub(crate) fn add(ends: &mut Ends, feature: &str, at: i64) {
    let e = ends.entry(feature.to_string()).or_insert(at);
    *e = (*e).max(at);
}

fn merge(ends: &mut Ends, more: &Ends) {
    more.iter().for_each(|(f, at)| add(ends, f, *at));
}

// PRIVACY: a term that started before the last end is over, whatever settings.json and its signature say.
pub(crate) fn ended(ends: &Ends, terms: &BypassTerms) -> Vec<BypassFeature> {
    terms
        .iter()
        .filter(|(f, t)| ends.get(f.id()).is_some_and(|at| t.from.timestamp_millis() <= *at))
        .map(|(f, _)| f)
        .collect()
}

fn read_file(home: &Path) -> Option<Ends> {
    match fs::read_to_string(DataPaths::bypass_ended_file(home)) {
        Ok(raw) => serde_json::from_str(&raw).ok(),
        Err(e) if e.kind() == ErrorKind::NotFound => Some(Ends::new()),
        Err(_) => None,
    }
}

fn read_db(db: &EncryptedStore) -> Option<Ends> {
    match db.get_meta(BYPASS_ENDED_META) {
        Ok(None) => Some(Ends::new()),
        Ok(Some(raw)) => serde_json::from_str(&raw).ok(),
        Err(_) => None,
    }
}

// PRIVACY: None means that an end may be missing, so nothing may start from the stored values.
pub(crate) fn read(home: &Path, db: &EncryptedStore) -> Option<Ends> {
    let mut ends = read_db(db)?;
    merge(&mut ends, &read_file(home)?);
    Some(ends)
}

// PRIVACY: the encrypted history is the place for it. Without the data key the times wait in a small file, which can only ever turn a bypass off.
pub(crate) fn save(home: &Path, db: Option<&EncryptedStore>, new: &Ends) -> Saved {
    // LOCK: held over read, merge and write, so two ends at once cannot lose each other.
    let _saving = ENDS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let path = DataPaths::bypass_ended_file(home);
    let all = BypassFeature::ALL.iter().all(|f| new.contains_key(f.id()));
    let waiting = read_file(home);
    let mut ends = waiting.clone().unwrap_or_default();
    merge(&mut ends, new);
    if ends.is_empty() {
        return if waiting.is_some() { Saved::History } else { Saved::No };
    }
    if let Some(db) = db
        && save_db(db, &ends)
    {
        if (waiting.is_some() || all)
            && let Err(e) = fs::remove_file(&path)
            && e.kind() != ErrorKind::NotFound
        {
            Log::warn_err("bypass: waiting end not deleted", &format!("{:?}", e.kind()));
        }
        return Saved::History;
    }
    if waiting.is_none() && !all {
        return Saved::No;
    }
    let json = serde_json::to_string(&ends).unwrap_or_default();
    match crate::atomic_file::write(&path, json.as_bytes()) {
        Ok(()) => Saved::File,
        Err(e) => {
            Log::warn_err("bypass: end not saved, tried again", &format!("{:?}", e.kind()));
            Saved::No
        }
    }
}

// PRIVACY: only after a checked turn-on whose new term is signed, which leaves nothing older to come back. An end in the future, from a clock that was ahead or a planted file, would otherwise end every later bypass at each start.
pub(crate) fn forget(home: &Path, db: &EncryptedStore, features: &[BypassFeature]) -> bool {
    // LOCK: as in save.
    let _saving = ENDS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut ends) = read(home, db) else {
        return false;
    };
    let before = ends.len();
    ends.retain(|f, _| !features.iter().any(|x| x.id() == f));
    if ends.len() == before {
        return true;
    }
    let json = serde_json::to_string(&ends).unwrap_or_default();
    if let Err(e) = db.set_meta(BYPASS_ENDED_META, Some(&json)) {
        Log::warn_err("bypass: old end not cleared", &e.to_string());
        return false;
    }
    match fs::remove_file(DataPaths::bypass_ended_file(home)) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Log::warn_err("bypass: waiting end not deleted", &format!("{:?}", e.kind()));
            false
        }
        _ => true,
    }
}

fn save_db(db: &EncryptedStore, ends: &Ends) -> bool {
    let mut all = read_db(db).unwrap_or_default();
    merge(&mut all, ends);
    let json = serde_json::to_string(&all).unwrap_or_default();
    match db.set_meta(BYPASS_ENDED_META, Some(&json)) {
        Ok(()) => true,
        Err(e) => {
            Log::warn_err("bypass: end not saved in the history", &e.to_string());
            false
        }
    }
}
