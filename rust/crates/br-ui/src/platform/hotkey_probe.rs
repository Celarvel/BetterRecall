// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! `ShortcutRules.TryParse` + `Win32.HotkeyFree` port: whether another process already holds a global hotkey.

/// `RegisterHotKey` modifier bits.
const MOD_ALT: u32 = 0x1;
const MOD_CONTROL: u32 = 0x2;
const MOD_SHIFT: u32 = 0x4;
const MOD_WIN: u32 = 0x8;

/// `HotkeyFormat.VirtualKey` named keys (canonical names `hotkey_from_keystroke` writes).
const NAMED: &[(u32, &str)] = &[
    (0x20, "Space"),
    (0x21, "PageUp"),
    (0x22, "PageDown"),
    (0x23, "End"),
    (0x24, "Home"),
    (0x25, "Left"),
    (0x26, "Up"),
    (0x27, "Right"),
    (0x28, "Down"),
    (0x2C, "PrintScreen"),
    (0x2D, "Insert"),
    (0x2E, "Delete"),
    (0x13, "Pause"),
    (0xBA, ";"),
    (0xBB, "="),
    (0xBC, ","),
    (0xBD, "-"),
    (0xBE, "."),
    (0xBF, "/"),
    (0xC0, "`"),
    (0xDB, "["),
    (0xDC, "\\"),
    (0xDD, "]"),
    (0xDE, "'"),
];

/// `HotkeyFormat.VirtualKey`: virtual-key code of a canonical key name.
fn virtual_key(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphanumeric() {
        return Some(u32::from(b[0].to_ascii_uppercase()));
    }
    if let Some(d) = key.strip_prefix("NumPad")
        && d.len() == 1
        && let Some(n) = d.chars().next().and_then(|c| c.to_digit(10))
    {
        return Some(0x60 + n);
    }
    if let Some(rest) = key.strip_prefix('F')
        && let Ok(f) = rest.parse::<u32>()
        && (1..=24).contains(&f)
    {
        return Some(0x6F + f);
    }
    NAMED.iter().find(|(_, name)| *name == key).map(|(vk, _)| *vk)
}

/// `ShortcutRules.TryParse`: a stored combo ("Ctrl+Alt+K") as `RegisterHotKey` modifiers and virtual key.
pub fn parse(combo: &str) -> Option<(u32, u32)> {
    let combo = combo.trim();
    let (mods_part, key) = match combo.rfind('+') {
        // "Ctrl+=" etc.: the key is everything after the last separator; a trailing '+' has no key
        Some(i) if i + 1 < combo.len() => (&combo[..i], &combo[i + 1..]),
        _ => return None,
    };
    let mut mods = 0u32;
    for m in mods_part.split('+') {
        let bit = match m {
            "Ctrl" => MOD_CONTROL,
            "Alt" => MOD_ALT,
            "Shift" => MOD_SHIFT,
            "Win" => MOD_WIN,
            _ => return None,
        };
        if mods & bit != 0 {
            return None;
        }
        mods |= bit;
    }
    if mods & (MOD_CONTROL | MOD_ALT | MOD_WIN) == 0 {
        return None;
    }
    let vk = virtual_key(key)?;
    Some((mods, vk))
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterHotKey(hwnd: *mut core::ffi::c_void, id: i32, modifiers: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hwnd: *mut core::ffi::c_void, id: i32) -> i32;
}

/// `Win32.HotkeyFree`: true when no process holds this global hotkey; registers it on the calling thread and frees it
/// at once. A combo that does not parse is not checked here (true), as in `ShortcutsPage.Check`.
pub fn hotkey_free(combo: &str) -> bool {
    let Some((mods, vk)) = parse(combo) else {
        return true;
    };
    probe(mods, vk)
}

#[cfg(windows)]
fn probe(mods: u32, vk: u32) -> bool {
    const PROBE_ID: i32 = 0xBF00;
    const MOD_NOREPEAT: u32 = 0x4000;
    // SAFETY: a null HWND ties the hotkey to this thread; it is freed again before returning.
    unsafe {
        if RegisterHotKey(core::ptr::null_mut(), PROBE_ID, mods | MOD_NOREPEAT, vk) == 0 {
            return false;
        }
        UnregisterHotKey(core::ptr::null_mut(), PROBE_ID);
    }
    true
}

#[cfg(not(windows))]
fn probe(_mods: u32, _vk: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_combos() {
        assert_eq!(parse("Ctrl+Alt+K"), Some((MOD_CONTROL | MOD_ALT, 0x4B)));
        assert_eq!(parse("Win+Shift+F12"), Some((MOD_WIN | MOD_SHIFT, 0x7B)));
        assert_eq!(parse("Ctrl+="), Some((MOD_CONTROL, 0xBB)));
        assert_eq!(parse("Alt+Space"), Some((MOD_ALT, 0x20)));
        assert_eq!(parse("Ctrl+NumPad5"), Some((MOD_CONTROL, 0x65)));
        assert_eq!(parse("Shift+K"), None);
        assert_eq!(parse("K"), None);
        assert_eq!(parse("Ctrl+"), None);
        assert_eq!(parse("Ctrl+Ctrl+K"), None);
        assert_eq!(parse(""), None);
    }
}
