// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Takes this program's tray notifications off the screen and out of the notification centre.
//! Windows gives a tray icon its own notification id; it is found by the path of the program.

use std::sync::mpsc;
use std::time::Duration;

use windows::UI::Notifications::ToastNotificationManager;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

const ICONS_KEY: &str = "Control Panel\\NotifyIconSettings";
const LONGEST: Duration = Duration::from_millis(500);

pub fn clear_own() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = exe.to_string_lossy().into_owned();
    let (tx, rx) = mpsc::channel();
    let started = std::thread::Builder::new().name("toast-clear".to_string()).spawn(move || {
        let _ = tx.send(clear_for(&exe));
    });
    started.is_ok() && rx.recv_timeout(LONGEST).unwrap_or(false)
}

fn clear_for(exe: &str) -> bool {
    let ids = icon_ids(exe);
    if ids.is_empty() {
        return false;
    }
    let Ok(history) = ToastNotificationManager::History() else {
        return false;
    };
    let mut cleared = false;
    for id in ids {
        let app = HSTRING::from(format!("NotifyIconGeneratedAumid_{id}"));
        cleared |= history.ClearWithId(&app).is_ok();
    }
    cleared
}

pub fn is_path_of(stored: &str, exe: &str) -> bool {
    let (stored, exe) = (stored.to_lowercase(), exe.to_lowercase());
    match stored.strip_prefix('{').and_then(|s| s.split_once('}')) {
        Some((_, rest)) => rest.starts_with('\\') && exe.ends_with(rest),
        None => !stored.is_empty() && stored == exe,
    }
}

fn icon_ids(exe: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let key = HSTRING::from(ICONS_KEY);
    let mut root = HKEY::default();
    // SAFETY: the key name is NUL-terminated and root is a writable handle slot.
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &key, None, KEY_READ, &mut root) } != ERROR_SUCCESS {
        return ids;
    }
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: root is open, and name is writable for len characters.
        let err = unsafe { RegEnumKeyExW(root, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
        if err != ERROR_SUCCESS {
            break;
        }
        if read_path(root, &name).is_some_and(|p| is_path_of(&p, exe)) {
            ids.push(String::from_utf16_lossy(&name[..len as usize]));
        }
    }
    // SAFETY: root was opened above and is closed once.
    unsafe {
        let _ = RegCloseKey(root);
    }
    ids
}

fn read_path(root: HKEY, name: &[u16; 256]) -> Option<String> {
    let value = HSTRING::from("ExecutablePath");
    let mut buf = vec![0u16; 1024];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: name is NUL-terminated by RegEnumKeyExW, and buf is writable for bytes.
    let err = unsafe {
        RegGetValueW(root, PCWSTR(name.as_ptr()), &value, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
    };
    (err == ERROR_SUCCESS)
        .then(|| String::from_utf16_lossy(&buf[..(bytes as usize / 2).min(buf.len())]).trim_end_matches('\0').to_string())
}
