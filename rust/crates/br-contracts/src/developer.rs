// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Developer Mode helpers shared across BetterRecall crates.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::json::parse_jsonc_object;
use crate::layout::DataPaths;
use crate::settings::Settings;

// DEVMODE-WIRE: add developer.mode (false -> true) to br_contracts::privacy_guard::weakened_keys so turning Developer Mode on requires fresh presence (Hello/password) and turning it off does not.

/// Pure check for whether Developer Mode is enabled in `s`.
pub fn mode_on(s: &Settings) -> bool {
    s.developer.mode
}

/// Effective `security.requireUnlock`: false while Developer Mode is on, without modifying the
/// stored setting.
pub fn effective_require_unlock(s: &Settings) -> bool {
    !mode_on(s) && s.security.require_unlock
}

/// Effective fake-inference flag.
///
/// In dev/test builds (`!release_build`), either `developer.mode` or the internal
/// `inference.fake` key enables fake inference. In release builds (`release_build`), fake
/// inference follows `developer.mode` alone and a stored `inference.fake=true` is ignored.
pub fn effective_fake_inference(s: &Settings, release_build: bool) -> bool {
    if release_build {
        mode_on(s)
    } else {
        mode_on(s) || s.inference.fake
    }
}

/// True when a release build ignores a stored `inference.fake=true` because Developer Mode is off
/// (callers log one warning line).
pub fn ignored_stored_fake(s: &Settings, release_build: bool) -> bool {
    release_build && !mode_on(s) && s.inference.fake
}

/// Small lenient reader of `<home>\settings.json` -> `developer.mode` for early startup and
/// integrity checks (no key needed; forgeable by same-user code by design, signalled by the
/// Developer Mode / damaged-files banners).
pub fn read_mode_from_home(home: &Path) -> bool {
    let path = DataPaths::settings_file(home);
    let Ok(text) = fs::read_to_string(&path) else {
        return false;
    };
    let Ok(obj) = parse_jsonc_object(&text) else {
        return false;
    };
    obj.get("developer")
        .and_then(|v| v.get("mode"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// True while `<home>\developer-mode-used` exists (Developer Mode was turned on at least once
/// since the last full data deletion).
pub fn taint_file_exists(home: &Path) -> bool {
    DataPaths::developer_mode_used_file(home).is_file()
}

/// Appends one UTC timestamp line to `<home>\developer-mode-used`, creating the file on first use.
pub fn record_taint(home: &Path, utc_line: &str) -> std::io::Result<()> {
    fs::create_dir_all(home)?;
    let path = DataPaths::developer_mode_used_file(home);
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{utc_line}")
}

/// Pure transition helper: turning `developer.mode` from `false` to `true` weakens protection;
/// turning it from `true` to `false` (or leaving it unchanged) does not.
pub fn developer_mode_weakened(before: &Settings, after: &Settings) -> bool {
    !mode_on(before) && mode_on(after)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::validate_settings;

    fn temp_home(tag: &str) -> std::path::PathBuf {
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("br-devmode-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn developer_mode_defaults_false_and_validates() {
        let mut s = Settings::default();
        assert!(!mode_on(&s));
        assert_eq!(validate_settings(&s), None);

        s.developer.mode = true;
        assert!(mode_on(&s));
        assert_eq!(validate_settings(&s), None);

        let parsed: Settings = serde_json::from_str(r#"{"developer":{"mode":true}}"#).unwrap();
        assert!(mode_on(&parsed));
        assert_eq!(validate_settings(&parsed), None);
    }

    #[test]
    fn developer_mode_transition_weakening_direction() {
        let off = Settings::default();
        let mut on = Settings::default();
        on.developer.mode = true;

        assert!(developer_mode_weakened(&off, &on));
        assert!(!developer_mode_weakened(&on, &off));
        assert!(!developer_mode_weakened(&off, &off));
        assert!(!developer_mode_weakened(&on, &on));
    }

    #[test]
    fn effective_require_unlock_follows_developer_mode_without_mutating_setting() {
        let mut s = Settings::default();
        s.security.require_unlock = true;
        assert!(effective_require_unlock(&s));

        s.developer.mode = true;
        assert!(!effective_require_unlock(&s));
        assert!(s.security.require_unlock, "stored setting stays true");

        s.developer.mode = false;
        assert!(effective_require_unlock(&s));
    }

    #[test]
    fn release_build_rule_for_inference_fake() {
        let mut s = Settings::default();
        assert!(!effective_fake_inference(&s, false));
        assert!(!effective_fake_inference(&s, true));
        assert!(!ignored_stored_fake(&s, false));
        assert!(!ignored_stored_fake(&s, true));

        // Stored inference.fake=true only: active in dev/test builds, ignored in release builds.
        s.inference.fake = true;
        assert!(effective_fake_inference(&s, false));
        assert!(!effective_fake_inference(&s, true));
        assert!(!ignored_stored_fake(&s, false));
        assert!(ignored_stored_fake(&s, true));

        // Developer Mode on: active in both dev/test and release builds.
        s.developer.mode = true;
        assert!(effective_fake_inference(&s, false));
        assert!(effective_fake_inference(&s, true));
        assert!(!ignored_stored_fake(&s, true));

        // Developer Mode on alone (inference.fake=false): active in both.
        s.inference.fake = false;
        assert!(effective_fake_inference(&s, false));
        assert!(effective_fake_inference(&s, true));
        assert!(!ignored_stored_fake(&s, true));
    }

    #[test]
    fn lenient_home_reader_handles_missing_invalid_and_jsonc() {
        let home = temp_home("reader");
        assert!(!read_mode_from_home(&home));

        fs::write(DataPaths::settings_file(&home), "not json {").unwrap();
        assert!(!read_mode_from_home(&home));

        fs::write(
            DataPaths::settings_file(&home),
            "// comment\n{ \"developer\": { \"mode\": true, }, }\n",
        )
        .unwrap();
        assert!(read_mode_from_home(&home));

        fs::write(
            DataPaths::settings_file(&home),
            r#"{"developer":{"mode":false}}"#,
        )
        .unwrap();
        assert!(!read_mode_from_home(&home));

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn taint_marker_created_and_appended() {
        let home = temp_home("taint");
        assert!(!taint_file_exists(&home));

        record_taint(&home, "2026-12-05T10:00:00Z").unwrap();
        assert!(taint_file_exists(&home));

        record_taint(&home, "2026-12-05T11:00:00Z").unwrap();
        let content = fs::read_to_string(DataPaths::developer_mode_used_file(&home)).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines, vec!["2026-12-05T10:00:00Z", "2026-12-05T11:00:00Z"]);

        let _ = fs::remove_dir_all(&home);
    }
}
