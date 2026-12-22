// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! `Win32.HotkeyFree` port: whether another process already holds a global hotkey.

use br_contracts::Hotkey;

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterHotKey(hwnd: *mut core::ffi::c_void, id: i32, modifiers: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hwnd: *mut core::ffi::c_void, id: i32) -> i32;
}

pub fn hotkey_free(combo: &str) -> bool {
    Hotkey::parse(combo).is_none_or(|hk| probe(hk.modifiers, hk.virtual_key))
}

#[cfg(windows)]
fn probe(mods: u32, vk: u32) -> bool {
    const PROBE_ID: i32 = 0xBF00;
    const MOD_NOREPEAT: u32 = 0x4000;
    // SAFETY: null HWND registers the temporary probe hotkey on the calling thread and immediately unregisters it on success.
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
