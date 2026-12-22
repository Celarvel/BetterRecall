// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Keeps the last valid retention and size limits in the store, so a lost settings.json never deletes history.

use std::sync::Mutex;

use br_contracts::Settings;
use serde_json::{Map, Value, json};

use crate::log::Log;
use crate::settings_store::SettingsStore;
use crate::store::{EncryptedStore, StoreError};

pub const RETENTION_META_KEY: &str = "retention_kept";

static SETTLE: Mutex<()> = Mutex::new(());

// PRIVACY: false means the limits in use are not known to be the user's, so nothing may be deleted by age or size.
pub fn settle(settings: &SettingsStore, store: &EncryptedStore) -> bool {
    let (ok, changed) = {
        // LOCK: covers reading the limits and writing the copy, so an older value cannot overwrite a newer one. Dropped before the listeners run, which take it.
        let _g = SETTLE.lock().unwrap_or_else(|e| e.into_inner());
        settle_locked(settings, store)
    };
    if changed {
        settings.renotify();
    }
    ok
}

fn settle_locked(settings: &SettingsStore, store: &EncryptedStore) -> (bool, bool) {
    if settings.load_error().is_some() {
        return (false, false);
    }
    let lost = settings.lost_limits();
    let raw = match store.get_meta(RETENTION_META_KEY) {
        Ok(v) => v,
        Err(e) => {
            Log::warn_err("retention: saved limits could not be read", &e.to_string());
            return (lost.is_empty(), false);
        }
    };
    let saved: Map<String, Value> = raw
        .as_deref()
        .and_then(|j| serde_json::from_str(j).ok())
        .unwrap_or_default();

    let mut changed = false;
    if !lost.is_empty() {
        let mut known = lost.iter().all(|k| saved.contains_key(*k));
        if known {
            let values = lost.iter().map(|k| ((*k).to_string(), saved[*k].clone())).collect();
            match settings.restore_limits(&values, &lost) {
                Some(c) => changed = c,
                None => known = false,
            }
        }
        if !known {
            match limits_of_history(settings, store, &lost) {
                Ok(values) => changed = settings.restore_limits(&values, &lost).unwrap_or(false),
                Err(e) => {
                    Log::warn_err("retention: the age of the history could not be read", &e.to_string());
                    return (false, false);
                }
            }
        }
        if changed {
            let s = settings.current();
            Log::warn(&format!(
                "settings.json had no valid retention or storage limits; {}: {} days, thinning after {}, {} GB",
                if known { "the last ones are back" } else { "limits that keep the whole history are used" },
                s.retention.days, s.retention.progressive_after_days, s.storage.max_gb
            ));
        }
    }

    let now = settings.limits();
    if now != saved
        && let Err(e) = store.set_meta(RETENTION_META_KEY, Some(&Value::Object(now).to_string()))
    {
        Log::warn_err("retention: limits not saved", &e.to_string());
    }
    (true, changed)
}

fn limits_of_history(
    settings: &SettingsStore,
    store: &EncryptedStore,
    lost: &[&'static str],
) -> Result<Map<String, Value>, StoreError> {
    let default = Settings::default().retention;
    let mut out = Map::new();
    let Some(oldest) = store.history_days()? else {
        return Ok(out);
    };
    if lost.contains(&"retention.days") && oldest > i64::from(default.days) {
        out.insert("retention.days".to_string(), json!((oldest + 1).min(3650)));
    }
    if lost.iter().any(|k| k.starts_with("retention.progressive")) {
        out.insert("retention.progressiveAfterDays".to_string(), json!(0));
    }
    if settings.current().storage.overwrite
        && lost.iter().any(|k| matches!(*k, "storage.maxGb" | "storage.minFreeGb"))
    {
        out.insert("storage.overwrite".to_string(), json!(false));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_set_while_the_lost_ones_are_put_back_stays() {
        let _why = br_testwhy::why!("r-s21c R5: a limit saved between reading the lost ones and putting them back was overwritten with the old value; only limits that are still lost are put back");
        let base = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, Into::into);
        for patch in [json!({"retention": {"days": 14}}), json!({"retention": {"days": 14, "progressiveAfterDays": 3, "progressiveOverDays": 14}, "storage": {"maxGb": 50, "minFreeGb": 5}})] {
            let home = base.join(format!("limits-{}", std::process::id()));
            std::fs::create_dir_all(&home).unwrap();
            let s = SettingsStore::load(&home);
            let lost = s.lost_limits();
            assert!(lost.contains(&"retention.days") && lost.contains(&"storage.maxGb"), "{lost:?}");
            assert_eq!(None, s.try_update(&patch));
            let still = s.lost_limits().contains(&"storage.maxGb");
            let old = json!({"retention.days": 365, "storage.maxGb": 200});
            assert!(s.restore_limits(old.as_object().unwrap(), &lost).is_some());
            assert_eq!((14, if still { 200 } else { 50 }), (s.current().retention.days, s.current().storage.max_gb));
            assert!(s.lost_limits().is_empty());
            std::fs::remove_dir_all(&home).unwrap();
        }
    }
}
