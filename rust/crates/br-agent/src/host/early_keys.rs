// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Panic, lock and pause keys while the agent starts and its window is not there yet.

use std::path::Path;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use br_contracts::Hotkey;
use br_core::SettingsStore;
use chrono::Utc;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, KillTimer, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetTimer, WM_HOTKEY, WM_QUIT, WM_TIMER,
};

use crate::host::agent_state::{PauseController, ReadGate};
use crate::host::hold_file::HoldFile;
use crate::util::AgentLog;

const TRY_AGAIN_MS: u32 = 100;

pub struct EarlyKeys {
    thread: Option<JoinHandle<Vec<&'static str>>>,
    id: u32,
}

impl EarlyKeys {
    // PRIVACY: a restore or an update can take a while before the agent has its window; these keys must not be lost meanwhile.
    pub fn start(home: &Path) -> Option<Self> {
        let h = SettingsStore::read_only(home).hotkeys;
        let keys: Vec<(&'static str, Hotkey)> = [("panic", h.panic), ("lock", h.lock), ("pause", h.pause)]
            .into_iter()
            .filter_map(|(name, text)| Some((name, Hotkey::parse(&text)?)))
            .collect();
        if keys.is_empty() {
            return None;
        }
        let home = home.to_path_buf();
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("BetterRecall.EarlyKeys".to_string())
            .spawn(move || listen(&home, &keys, &tx))
            .ok()?;
        let id = rx.recv().ok()?;
        Some(Self { thread: Some(thread), id })
    }

    pub fn stop(mut self) -> Vec<&'static str> {
        self.end()
    }

    fn end(&mut self) -> Vec<&'static str> {
        let Some(t) = self.thread.take() else {
            return Vec::new();
        };
        // SAFETY: id names a thread that has a message queue and ends only after this message.
        if unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_err() && !t.is_finished() {
            AgentLog::warn("early keys: the listener does not end");
            return Vec::new();
        }
        t.join().unwrap_or_default()
    }

    #[doc(hidden)]
    pub fn press_for_test(&self, n: usize) {
        // SAFETY: id names the listener thread, which has a message queue.
        let _ = unsafe { PostThreadMessageW(self.id, WM_HOTKEY, WPARAM(n), LPARAM(0)) };
    }
}

impl Drop for EarlyKeys {
    fn drop(&mut self) {
        self.end();
    }
}

fn listen(home: &Path, keys: &[(&'static str, Hotkey)], ready: &mpsc::Sender<u32>) -> Vec<&'static str> {
    let mut msg = MSG::default();
    // SAFETY: msg is a valid writable MSG; the call only creates the message queue of this thread.
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    let mut open: Vec<usize> = (0..keys.len()).collect();
    take_keys(keys, &mut open);
    // PRIVACY: after a restart the old process may hold its keys for a moment longer, so a key that is taken is tried again until the window has its own.
    // SAFETY: without a window the timer belongs to this thread and posts WM_TIMER to its queue; it is ended below.
    let timer = if open.is_empty() { 0 } else { unsafe { SetTimer(None, 0, TRY_AGAIN_MS, None) } };
    // SAFETY: GetCurrentThreadId has no preconditions.
    let _ = ready.send(unsafe { GetCurrentThreadId() });
    let mut pressed = Vec::new();
    // SAFETY: msg is a valid writable MSG owned by this thread.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if msg.message == WM_HOTKEY
            && let Some((name, _)) = keys.get(msg.wParam.0)
            && !pressed.contains(name)
        {
            pressed.push(*name);
            hold(home, name);
        } else if msg.message == WM_TIMER && !open.is_empty() {
            take_keys(keys, &mut open);
        }
    }
    if timer != 0 {
        // SAFETY: timer was returned by SetTimer on this thread.
        let _ = unsafe { KillTimer(None, timer) };
    }
    for n in 0..keys.len() {
        // SAFETY: the keys were registered by this thread.
        let _ = unsafe { UnregisterHotKey(None, n as i32) };
    }
    pressed
}

fn take_keys(keys: &[(&'static str, Hotkey)], open: &mut Vec<usize>) {
    open.retain(|&n| {
        let k = &keys[n].1;
        // SAFETY: without a window the key belongs to this thread, and n is a plain number.
        unsafe { RegisterHotKey(None, n as i32, HOT_KEY_MODIFIERS(k.modifiers) | MOD_NOREPEAT, k.virtual_key) }.is_err()
    });
}

// PRIVACY: written at once, so the key counts even if this start ends before the window is there. A second press deletes nothing here, and no key ends a pause.
fn hold(home: &Path, name: &str) {
    let sw = Instant::now();
    let (file, gate, pause) = (HoldFile::new(home), ReadGate::default(), PauseController::new());
    let extra = file.restore(&gate, &pause, Utc::now());
    match name {
        "panic" => {
            pause.set("panic", None);
            gate.lock_by_user();
        }
        "lock" => gate.lock_by_user(),
        _ => pause.set("user", None),
    }
    file.save(&gate, &pause, || extra);
    AgentLog::info(&format!("early key {name}, kept in {} ms", sw.elapsed().as_millis()));
}
