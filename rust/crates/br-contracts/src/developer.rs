// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Developer Mode helpers shared across BetterRecall crates.

use std::cell::Cell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::json::{dotnet_base64, parse_jsonc_object};
use crate::layout::DataPaths;
use crate::settings::Settings;

/// Registry subkey under `HKLM` that gates Developer Mode at the machine level (requires UAC to
/// create; user has ReadKey + Delete only).
pub const MACHINE_FLAG_SUBKEY: &str = r"SOFTWARE\Celarvel\BetterRecall\DeveloperMode";

/// DWORD value name inside [`MACHINE_FLAG_SUBKEY`] (must equal `1`).
pub const MACHINE_FLAG_VALUE: &str = "On";

thread_local! {
    static MACHINE_FLAG_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Runs `f` with [`machine_flag_present`] returning `flag` on the current thread without touching
/// `HKLM`. Restores the previous override on return or panic.
pub fn with_machine_flag_override<T>(flag: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            MACHINE_FLAG_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let prev = MACHINE_FLAG_OVERRIDE.with(|c| c.replace(Some(flag)));
    let _reset = Reset(prev);
    f()
}

/// Pure check for whether Developer Mode is enabled in `s` (setting only; see [`active`]).
pub fn mode_on(s: &Settings) -> bool {
    s.developer.mode
}

/// Pure combination of the setting and the machine flag: Developer Mode is active only when both
/// are true.
pub fn active_with(mode: bool, flag: bool) -> bool {
    mode && flag
}

/// True when `HKLM\SOFTWARE\Celarvel\BetterRecall\DeveloperMode` exists and its `On` DWORD equals
/// `1`. Returns `false` on any error (missing key, access denied, wrong type, non-Windows).
pub fn machine_flag_present() -> bool {
    if let Some(v) = MACHINE_FLAG_OVERRIDE.with(Cell::get) {
        return v;
    }
    read_machine_flag_from_registry()
}

#[cfg(windows)]
fn read_machine_flag_from_registry() -> bool {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_DWORD, REG_VALUE_TYPE,
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::PCWSTR;

    let subkey_w: Vec<u16> = MACHINE_FLAG_SUBKEY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let value_w: Vec<u16> = MACHINE_FLAG_VALUE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let mut hkey = HKEY::default();
    let open_err = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        )
    };
    if open_err != ERROR_SUCCESS {
        return false;
    }

    let mut val_type = REG_VALUE_TYPE::default();
    let mut data = [0u8; 4];
    let mut len = data.len() as u32;
    let query_err = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some(data.as_mut_ptr()),
            Some(&mut len),
        )
    };
    let _ = unsafe { RegCloseKey(hkey) };

    query_err == ERROR_SUCCESS
        && val_type == REG_DWORD
        && len == 4
        && u32::from_le_bytes(data) == 1
}

#[cfg(not(windows))]
fn read_machine_flag_from_registry() -> bool {
    false
}

/// Deletes `HKLM\SOFTWARE\Celarvel\BetterRecall\DeveloperMode` using `RegDeleteKeyW` (allowed by
/// the user's `Delete` ACL right without elevation). Missing key is treated as `Ok(())`.
#[cfg(windows)]
pub fn delete_machine_flag() -> std::io::Result<()> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RegDeleteKeyW};
    use windows::core::PCWSTR;

    let subkey_w: Vec<u16> = MACHINE_FLAG_SUBKEY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let err = unsafe { RegDeleteKeyW(HKEY_LOCAL_MACHINE, PCWSTR(subkey_w.as_ptr())) };
    if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(err.0 as i32))
    }
}

/// Deletes `HKLM\SOFTWARE\Celarvel\BetterRecall\DeveloperMode` (no-op on non-Windows).
#[cfg(not(windows))]
pub fn delete_machine_flag() -> std::io::Result<()> {
    Ok(())
}

/// True when Developer Mode is active: `developer.mode` is true AND the machine flag exists.
pub fn active(s: &Settings) -> bool {
    active_with(mode_on(s), machine_flag_present())
}

/// Pure check for effective `security.requireUnlock` given an explicit machine flag state.
pub fn effective_require_unlock_with(s: &Settings, flag: bool) -> bool {
    !active_with(mode_on(s), flag) && s.security.require_unlock
}

/// Effective `security.requireUnlock`: false while Developer Mode is active, without modifying
/// the stored setting.
pub fn effective_require_unlock(s: &Settings) -> bool {
    !active(s) && s.security.require_unlock
}

/// Validates that `sid` strictly matches `^S-1-5-21(-\d+){4}$` (ASCII digits only).
pub fn is_valid_user_sid(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-5-21-") else {
        return false;
    };
    let mut count = 0usize;
    for part in rest.split('-') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        count += 1;
    }
    count == 4
}

/// Builds the elevated PowerShell script that creates
/// `HKLM:\SOFTWARE\Celarvel\BetterRecall\DeveloperMode`, sets `On`=1 (DWORD), disables
/// inheritance, and sets the ACL: SYSTEM and BUILTIN\Administrators FullControl; `user_sid`
/// ReadKey + Delete only (no SetValue, no CreateSubKey).
///
/// Refuses any SID that does not match `^S-1-5-21(-\d+){4}$`.
pub fn build_enable_flag_script(user_sid: &str) -> Result<String, &'static str> {
    if !is_valid_user_sid(user_sid) {
        return Err("invalid user SID");
    }
    Ok(format!(
        concat!(
            "$ErrorActionPreference = 'Stop'\n",
            "$p = 'HKLM:\\SOFTWARE\\Celarvel\\BetterRecall\\DeveloperMode'\n",
            "New-Item -Path $p -Force | Out-Null\n",
            "New-ItemProperty -Path $p -Name 'On' -Value 1 -PropertyType DWord -Force | Out-Null\n",
            "$acl = New-Object System.Security.AccessControl.RegistrySecurity\n",
            "$acl.SetAccessRuleProtection($true, $false)\n",
            "$none = [System.Security.AccessControl.InheritanceFlags]::None\n",
            "$prop = [System.Security.AccessControl.PropagationFlags]::None\n",
            "$allow = [System.Security.AccessControl.AccessControlType]::Allow\n",
            "$full = [System.Security.AccessControl.RegistryRights]::FullControl\n",
            "$userRights = [System.Security.AccessControl.RegistryRights]::ReadKey -bor [System.Security.AccessControl.RegistryRights]::Delete\n",
            "$acl.AddAccessRule((New-Object System.Security.AccessControl.RegistryAccessRule((New-Object System.Security.Principal.SecurityIdentifier('S-1-5-18')), $full, $none, $prop, $allow)))\n",
            "$acl.AddAccessRule((New-Object System.Security.AccessControl.RegistryAccessRule((New-Object System.Security.Principal.SecurityIdentifier('S-1-5-32-544')), $full, $none, $prop, $allow)))\n",
            "$acl.AddAccessRule((New-Object System.Security.AccessControl.RegistryAccessRule((New-Object System.Security.Principal.SecurityIdentifier('{user_sid}')), $userRights, $none, $prop, $allow)))\n",
            "Set-Acl -Path $p -AclObject $acl\n",
        ),
        user_sid = user_sid
    ))
}

/// Encodes `script` as UTF-16LE base64 for PowerShell `-EncodedCommand`.
pub fn encode_powershell_command(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    dotnet_base64::encode(&bytes)
}

/// Effective fake-inference flag.
///
/// In dev/test builds (`!release_build`), `inference.fake` alone enables fake inference. In
/// release builds (`release_build`), fake inference requires both `developer.mode` and
/// `inference.fake`; Developer Mode alone never turns on fake inference, and a stored
/// `inference.fake=true` is ignored while Developer Mode is off.
pub fn effective_fake_inference(s: &Settings, release_build: bool) -> bool {
    effective_fake_inference_with(s, release_build, machine_flag_present())
}

/// Pure form of [`effective_fake_inference`] with an explicit machine flag state. Release builds
/// need Developer Mode active (`developer.mode` AND the HKLM machine flag) plus `inference.fake`.
pub fn effective_fake_inference_with(s: &Settings, release_build: bool, flag: bool) -> bool {
    if release_build {
        active_with(mode_on(s), flag) && s.inference.fake
    } else {
        s.inference.fake
    }
}

/// True when a release build ignores a stored `inference.fake=true` because Developer Mode is not
/// active (callers log one warning line).
pub fn ignored_stored_fake(s: &Settings, release_build: bool) -> bool {
    ignored_stored_fake_with(s, release_build, machine_flag_present())
}

/// Pure form of [`ignored_stored_fake`] with an explicit machine flag state.
pub fn ignored_stored_fake_with(s: &Settings, release_build: bool, flag: bool) -> bool {
    release_build && !active_with(mode_on(s), flag) && s.inference.fake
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
    fn active_with_truth_table() {
        assert!(!active_with(false, false));
        assert!(!active_with(false, true));
        assert!(!active_with(true, false));
        assert!(active_with(true, true));
    }

    #[test]
    fn effective_require_unlock_follows_developer_mode_without_mutating_setting() {
        let mut s = Settings::default();
        s.security.require_unlock = true;
        assert!(effective_require_unlock_with(&s, false));
        assert!(effective_require_unlock_with(&s, true));

        s.developer.mode = true;
        // Setting on without machine flag: unlock stays required.
        assert!(effective_require_unlock_with(&s, false));
        // Both setting on and machine flag present: unlock relaxed, stored setting unchanged.
        assert!(!effective_require_unlock_with(&s, true));
        assert!(s.security.require_unlock, "stored setting stays true");

        with_machine_flag_override(false, || {
            assert!(!active(&s));
            assert!(effective_require_unlock(&s));
        });
        with_machine_flag_override(true, || {
            assert!(active(&s));
            assert!(!effective_require_unlock(&s));
        });

        s.developer.mode = false;
        assert!(effective_require_unlock_with(&s, true));
    }

    #[test]
    fn script_builder_validates_sid_and_encodes_utf16le_base64() {
        let bad_sids = [
            "",
            "S-1-5-18",
            "S-1-5-32-544",
            "S-1-5-21-1-2-3",
            "S-1-5-21-1-2-3-4-5",
            "S-1-5-21-1-2-3-",
            "S-1-5-21-1-2-3-4;",
            "S-1-5-21-1-2-3-4'",
            "S-1-5-21-1-2-3-4\n",
            "S-1-5-21-1-2-abc-4",
            " S-1-5-21-1-2-3-4",
            "S-1-5-21-1-2-3-4 ",
        ];
        for bad in bad_sids {
            assert!(!is_valid_user_sid(bad), "expected reject: {bad:?}");
            assert!(build_enable_flag_script(bad).is_err(), "expected err: {bad:?}");
        }

        let sid = "S-1-5-21-123456789-987654321-112233445-1001";
        assert!(is_valid_user_sid(sid));
        let script = build_enable_flag_script(sid).unwrap();
        assert!(script.contains(r"HKLM:\SOFTWARE\Celarvel\BetterRecall\DeveloperMode"));
        assert!(script.contains("-Name 'On' -Value 1 -PropertyType DWord"));
        assert!(script.contains("SetAccessRuleProtection($true, $false)"));
        assert!(script.contains("'S-1-5-18'"));
        assert!(script.contains("'S-1-5-32-544'"));
        assert!(script.contains("RegistryRights]::FullControl"));
        assert!(script.contains("RegistryRights]::ReadKey"));
        assert!(script.contains("RegistryRights]::Delete"));
        assert!(!script.contains("SetValue"));
        assert!(!script.contains("CreateSubKey"));
        assert!(script.contains(&format!("SecurityIdentifier('{sid}')")));

        // EncodedCommand is UTF-16LE base64 of the exact script.
        let b64 = encode_powershell_command(&script);
        let decoded_bytes = dotnet_base64::decode(&b64).unwrap();
        assert_eq!(decoded_bytes.len() % 2, 0);
        let (pairs, rest) = decoded_bytes.as_chunks::<2>();
        assert!(rest.is_empty());
        let units: Vec<u16> = pairs.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let round_trip = String::from_utf16(&units).unwrap();
        assert_eq!(round_trip, script);
    }

    #[test]
    fn release_build_rule_for_inference_fake() {
        let mut s = Settings::default();
        // Both off: fake inference off in both dev/test and release builds.
        assert!(!effective_fake_inference_with(&s, false, true));
        assert!(!effective_fake_inference_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, true));
        assert!(!ignored_stored_fake_with(&s, true, true));

        // Stored inference.fake=true only: active in dev/test builds, ignored in release builds.
        s.inference.fake = true;
        assert!(effective_fake_inference_with(&s, false, true));
        assert!(!effective_fake_inference_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, true));
        assert!(ignored_stored_fake_with(&s, true, true));

        // Both developer.mode=true and inference.fake=true: active in both builds.
        s.developer.mode = true;
        assert!(effective_fake_inference_with(&s, false, true));
        assert!(effective_fake_inference_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, true));
        assert!(!ignored_stored_fake_with(&s, true, true));

        // Developer Mode on alone (inference.fake=false): fake inference stays off in both builds.
        s.inference.fake = false;
        assert!(!effective_fake_inference_with(&s, false, true));
        assert!(!effective_fake_inference_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, true));
        assert!(!ignored_stored_fake_with(&s, true, true));
    }

    #[test]
    fn fake_needs_machine_flag_in_release() {
        let mut s = Settings::default();
        s.developer.mode = true;
        s.inference.fake = true;
        // Release build: developer.mode + inference.fake without the HKLM flag = no fake inference.
        assert!(!effective_fake_inference_with(&s, true, false));
        assert!(effective_fake_inference_with(&s, true, true));
        // Dev/test build: inference.fake alone decides.
        assert!(effective_fake_inference_with(&s, false, false));
        assert!(effective_fake_inference_with(&s, false, true));
    }

    #[test]
    fn ignored_stored_fake_when_flag_missing() {
        let mut s = Settings::default();
        s.developer.mode = true;
        s.inference.fake = true;
        assert!(ignored_stored_fake_with(&s, true, false));
        assert!(!ignored_stored_fake_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, false));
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
