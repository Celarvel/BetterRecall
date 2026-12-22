// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Global shortcut text: the one parser, key-code table and canonical form.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: u32,
    pub virtual_key: u32,
}

const MODIFIERS: [(u32, &str); 4] = [
    (Hotkey::MOD_CONTROL, "Ctrl"),
    (Hotkey::MOD_ALT, "Alt"),
    (Hotkey::MOD_SHIFT, "Shift"),
    (Hotkey::MOD_WIN, "Win"),
];

const NAMED_KEYS: &[(u32, &str)] = &[
    (0x13, "Pause"),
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

impl Hotkey {
    pub const MOD_ALT: u32 = 0x1;
    pub const MOD_CONTROL: u32 = 0x2;
    pub const MOD_SHIFT: u32 = 0x4;
    pub const MOD_WIN: u32 = 0x8;

    pub fn parse(text: &str) -> Option<Self> {
        let (mods, key) = text.rsplit_once('+')?;
        let virtual_key = Self::key_code(key.trim())?;
        let mut modifiers = 0;
        for part in mods.split('+').map(str::trim) {
            let (bit, _) = MODIFIERS.iter().find(|(_, name)| name.eq_ignore_ascii_case(part))?;
            if modifiers & bit != 0 {
                return None;
            }
            modifiers |= bit;
        }
        Some(Self { modifiers, virtual_key })
    }

    pub fn key_code(key: &str) -> Option<u32> {
        let b = key.as_bytes();
        if b.len() == 1 && b[0].is_ascii_alphanumeric() {
            return Some(u32::from(b[0].to_ascii_uppercase()));
        }
        if let [b'F' | b'f', _] | [b'F' | b'f', _, _] = b
            && let Ok(f) = key[1..].parse::<u32>()
            && (1..=24).contains(&f)
        {
            return Some(0x6F + f);
        }
        if let [prefix @ .., digit @ b'0'..=b'9'] = b
            && prefix.eq_ignore_ascii_case(b"NumPad")
        {
            return Some(0x60 + u32::from(digit - b'0'));
        }
        NAMED_KEYS.iter().find(|(_, name)| name.eq_ignore_ascii_case(key)).map(|(vk, _)| *vk)
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (bit, name) in MODIFIERS {
            if self.modifiers & bit != 0 {
                write!(f, "{name}+")?;
            }
        }
        match self.virtual_key {
            vk @ (0x30..=0x39 | 0x41..=0x5A) => write!(f, "{}", vk as u8 as char),
            vk @ 0x60..=0x69 => write!(f, "NumPad{}", vk - 0x60),
            vk @ 0x70..=0x87 => write!(f, "F{}", vk - 0x6F),
            vk => match NAMED_KEYS.iter().find(|(code, _)| *code == vk) {
                Some((_, name)) => f.write_str(name),
                None => write!(f, "0x{vk:02X}"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let _why = br_testwhy::why!("documented: Hotkey::parse parses shortcut strings into Win32 modifier masks and virtual-key codes (System Capabilities.md)");
        let cases = [
            ("Ctrl+Alt+Space", Hotkey::MOD_CONTROL | Hotkey::MOD_ALT, 0x20u32),
            ("Ctrl+Alt+P", Hotkey::MOD_CONTROL | Hotkey::MOD_ALT, b'P' as u32),
            ("ctrl + alt + shift + x", Hotkey::MOD_CONTROL | Hotkey::MOD_ALT | Hotkey::MOD_SHIFT, b'X' as u32),
            ("Win+F12", Hotkey::MOD_WIN, 0x7Bu32),
            ("Alt+1", Hotkey::MOD_ALT, b'1' as u32),
            ("Ctrl+=", Hotkey::MOD_CONTROL, 0xBBu32),
            ("Shift+PageDown", Hotkey::MOD_SHIFT, 0x22u32),
            ("Ctrl+NumPad7", Hotkey::MOD_CONTROL, 0x67u32),
            ("Win+Shift+PrintScreen", Hotkey::MOD_WIN | Hotkey::MOD_SHIFT, 0x2Cu32),
            ("Ctrl+Alt+;", Hotkey::MOD_CONTROL | Hotkey::MOD_ALT, 0xBAu32),
            ("Ctrl+Alt+=", Hotkey::MOD_CONTROL | Hotkey::MOD_ALT, 0xBBu32),
            ("Ctrl+Alt+-", Hotkey::MOD_CONTROL | Hotkey::MOD_ALT, 0xBDu32),
            ("Ctrl+Alt+\\", Hotkey::MOD_CONTROL | Hotkey::MOD_ALT, 0xDCu32),
            ("Ctrl+Alt+'", Hotkey::MOD_CONTROL | Hotkey::MOD_ALT, 0xDEu32),
            ("Ctrl+Alt+`", Hotkey::MOD_CONTROL | Hotkey::MOD_ALT, 0xC0u32),
            ("Alt+Pause", Hotkey::MOD_ALT, 0x13u32),
        ];
        for (text, mods, vk) in cases {
            let hk = Hotkey::parse(text)
                .unwrap_or_else(|| panic!("failed to parse {text}"));
            assert_eq!(mods, hk.modifiers, "text={text}");
            assert_eq!(vk, hk.virtual_key, "text={text}");
        }
    }

    #[test]
    fn rejects() {
        let _why = br_testwhy::why!("documented: Hotkey::parse rejects empty, bare keys, modifier-only, duplicate-modifier, multi-key, unknown, and F25 shortcut strings (agents.md 3.2)");
        for text in [
            "",
            "F9",
            "Ctrl+",
            "Ctrl++",
            "Ctrl+Plus",
            "Ctrl+Enter",
            "Ctrl+Alt",
            "Ctrl+Ctrl+A",
            "Ctrl+A+B",
            "Ctrl+Foo",
            "Ctrl+F25",
        ] {
            assert!(
                Hotkey::parse(text).is_none(),
                "expected None for {text:?}"
            );
        }
    }

    #[test]
    fn round_trips_format() {
        let _why = br_testwhy::why!("documented: Hotkey round-trips canonical shortcut strings for Settings and Shortcuts UI (System Capabilities.md)");
        for s in [
            "Ctrl+Alt+Space",
            "Ctrl+Alt+Shift+X",
            "Win+F12",
            "Ctrl+NumPad3",
            "Alt+PageDown",
            "Ctrl+Alt+;",
            "Ctrl+Alt+=",
            "Ctrl+Alt+-",
            "Shift+/",
            "Ctrl+Alt+[",
            "Ctrl+Alt+\\",
            "Ctrl+'",
            "Win+PrintScreen",
            "Ctrl+Insert",
        ] {
            let hk = Hotkey::parse(s).unwrap();
            assert_eq!(s, hk.to_string());
        }
    }
}
