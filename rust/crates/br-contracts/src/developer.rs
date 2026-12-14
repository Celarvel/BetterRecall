// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Developer Mode helpers shared across BetterRecall crates.

use std::cell::Cell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::json::{dotnet_base64, parse_jsonc_object};
use crate::layout::DataPaths;
use crate::settings::Settings;

pub const MACHINE_FLAG_SUBKEY: &str = r"SOFTWARE\Celarvel\BetterRecall\DeveloperMode";

pub const MACHINE_FLAG_VALUE: &str = "On";

thread_local! {
    static MACHINE_FLAG_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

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

pub fn dev_build() -> bool {
    matches!(option_env!("BR_DEV_BUILD"), Some("1"))
}

// PRIVACY: dev builds (build_installer.py --dev) count as the machine flag and turn on Developer
// Mode, Debug logs and capture of BetterRecall's own windows at every agent start.
pub fn apply_dev_build(s: &mut Settings) -> bool {
    let before = s.clone();
    s.developer.mode = true;
    s.log.level = "debug".to_string();
    s.security.exclude_own_windows = false;
    *s != before
}

pub fn mode_on(s: &Settings) -> bool {
    s.developer.mode
}

// PRIVACY: developer mode requires both the user setting and the admin-written HKLM flag.
pub fn active_with(mode: bool, flag: bool) -> bool {
    mode && flag
}

pub fn machine_flag_present() -> bool {
    if let Some(v) = MACHINE_FLAG_OVERRIDE.with(Cell::get) {
        return v;
    }
    if dev_build() {
        return true;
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
    // SAFETY: subkey_w is NUL-terminated UTF-16 and hkey is a valid stack out-pointer.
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
    // SAFETY: hkey is an open registry handle, value_w is NUL-terminated UTF-16, and data/len match the 4-byte buffer.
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
    // SAFETY: hkey was opened by RegOpenKeyExW above and is closed exactly once here.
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

#[cfg(windows)]
pub fn delete_machine_flag() -> std::io::Result<()> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RegDeleteKeyW};
    use windows::core::PCWSTR;

    let subkey_w: Vec<u16> = MACHINE_FLAG_SUBKEY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: subkey_w is a NUL-terminated UTF-16 subkey name under HKEY_LOCAL_MACHINE.
    let err = unsafe { RegDeleteKeyW(HKEY_LOCAL_MACHINE, PCWSTR(subkey_w.as_ptr())) };
    if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(err.0 as i32))
    }
}

#[cfg(not(windows))]
pub fn delete_machine_flag() -> std::io::Result<()> {
    Ok(())
}

pub fn active(s: &Settings) -> bool {
    active_with(mode_on(s), machine_flag_present())
}

pub fn effective_require_unlock_with(s: &Settings, flag: bool) -> bool {
    !active_with(mode_on(s), flag) && s.security.require_unlock
}

pub fn effective_require_unlock(s: &Settings) -> bool {
    !active(s) && s.security.require_unlock
}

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

pub fn encode_powershell_command(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    dotnet_base64::encode(&bytes)
}

pub fn effective_fake_inference(s: &Settings, release_build: bool) -> bool {
    effective_fake_inference_with(s, release_build, machine_flag_present())
}

// PRIVACY: release builds ignore inference.fake unless developer mode is active.
pub fn effective_fake_inference_with(s: &Settings, release_build: bool, flag: bool) -> bool {
    if release_build {
        active_with(mode_on(s), flag) && s.inference.fake
    } else {
        s.inference.fake
    }
}

pub fn ignored_stored_fake(s: &Settings, release_build: bool) -> bool {
    ignored_stored_fake_with(s, release_build, machine_flag_present())
}

pub fn ignored_stored_fake_with(s: &Settings, release_build: bool, flag: bool) -> bool {
    release_build && !active_with(mode_on(s), flag) && s.inference.fake
}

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

pub fn taint_file_exists(home: &Path) -> bool {
    DataPaths::developer_mode_used_file(home).is_file()
}

// PRIVACY: enabling developer mode writes a persistent taint marker to the data folder.
pub fn record_taint(home: &Path, utc_line: &str) -> std::io::Result<()> {
    fs::create_dir_all(home)?;
    let path = DataPaths::developer_mode_used_file(home);
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{utc_line}")
}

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
        let _why = br_testwhy::why!("documented: developer.mode defaults to false and validates as a bool setting (agents.md 3.10)");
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
        let _why = br_testwhy::why!("documented: turning developer.mode on weakens privacy protection and requires presence confirmation (agents.md 3.10)");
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
        let _why = br_testwhy::why!("PRIVACY tag (developer.rs): Developer Mode in release requires both developer.mode and the UAC HKLM flag (agents.md 2.1, 3.10)");
        assert!(!active_with(false, false));
        assert!(!active_with(false, true));
        assert!(!active_with(true, false));
        assert!(active_with(true, true));
    }

    #[test]
    fn effective_require_unlock_follows_developer_mode_without_mutating_setting() {
        let _why = br_testwhy::why!("documented: active Developer Mode makes effective security.requireUnlock false without mutating the stored value (agents.md 3.10)");
        let mut s = Settings::default();
        s.security.require_unlock = true;
        assert!(effective_require_unlock_with(&s, false));
        assert!(effective_require_unlock_with(&s, true));

        s.developer.mode = true;
        assert!(effective_require_unlock_with(&s, false));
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
        let _why = br_testwhy::why!("documented: UAC HKLM DeveloperMode script validates user SID and grants only ReadKey+Delete ACL to the user (agents.md 2.1, 3.10)");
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
        let _why = br_testwhy::why!("PRIVACY tag (developer.rs): release builds must ignore inference.fake unless Developer Mode is active (agents.md 3.10)");
        let mut s = Settings::default();
        assert!(!effective_fake_inference_with(&s, false, true));
        assert!(!effective_fake_inference_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, true));
        assert!(!ignored_stored_fake_with(&s, true, true));

        s.inference.fake = true;
        assert!(effective_fake_inference_with(&s, false, true));
        assert!(!effective_fake_inference_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, true));
        assert!(ignored_stored_fake_with(&s, true, true));

        s.developer.mode = true;
        assert!(effective_fake_inference_with(&s, false, true));
        assert!(effective_fake_inference_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, true));
        assert!(!ignored_stored_fake_with(&s, true, true));

        s.inference.fake = false;
        assert!(!effective_fake_inference_with(&s, false, true));
        assert!(!effective_fake_inference_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, true));
        assert!(!ignored_stored_fake_with(&s, true, true));
    }

    #[test]
    fn fake_needs_machine_flag_in_release() {
        let _why = br_testwhy::why!("e5dd349: fake inference was active in release without the HKLM flag; release builds must require developer.mode plus machine flag");
        let mut s = Settings::default();
        s.developer.mode = true;
        s.inference.fake = true;
        assert!(!effective_fake_inference_with(&s, true, false));
        assert!(effective_fake_inference_with(&s, true, true));
        assert!(effective_fake_inference_with(&s, false, false));
        assert!(effective_fake_inference_with(&s, false, true));
    }

    #[test]
    fn ignored_stored_fake_when_flag_missing() {
        let _why = br_testwhy::why!("e5dd349: stored inference.fake was not flagged as ignored when HKLM machine flag was missing in release builds");
        let mut s = Settings::default();
        s.developer.mode = true;
        s.inference.fake = true;
        assert!(ignored_stored_fake_with(&s, true, false));
        assert!(!ignored_stored_fake_with(&s, true, true));
        assert!(!ignored_stored_fake_with(&s, false, false));
    }

    #[test]
    fn lenient_home_reader_handles_missing_invalid_and_jsonc() {
        let _why = br_testwhy::why!("documented: settings.json uses lenient JSONC and missing or invalid files fail closed to developer.mode=false (agents.md 3.4, 3.10)");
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
        let _why = br_testwhy::why!("PRIVACY tag (developer.rs): enabling Developer Mode writes a persistent developer-mode-used taint marker in the data folder (agents.md 2.1)");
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

    #[test]
    fn dev_build_turns_on_developer_mode_debug_logs_and_own_window_capture() {
        let _why = br_testwhy::why!("PRIVACY tag (developer.rs): unsigned --dev builds force developer.mode on, log.level debug, and excludeOwnWindows off (agents.md 3.4, 3.10)");
        let mut s = Settings::default();
        assert!(apply_dev_build(&mut s));
        assert!(s.developer.mode);
        assert_eq!(s.log.level, "debug");
        assert!(!s.security.exclude_own_windows);
        assert!(validate_settings(&s).is_none());
        assert!(!apply_dev_build(&mut s));
        assert!(!dev_build(), "tests run on a normal build");
    }
}
