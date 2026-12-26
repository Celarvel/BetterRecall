// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::ptr;

use windows::Win32::Foundation::{GlobalFree, HANDLE};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::core::w;

fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> Result<(), String> {
    let alloc_len = bytes.len().max(1);
    // SAFETY: GlobalAlloc allocates alloc_len moveable bytes and returns an owned HGLOBAL freed on error or transferred to Windows via SetClipboardData.
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, alloc_len) }
        .map_err(|e| format!("GlobalAlloc({format}): {e}"))?;
    // SAFETY: hmem is a valid moveable HGLOBAL allocated above.
    let locked = unsafe { GlobalLock(hmem) };
    if locked.is_null() {
        // SAFETY: hmem is still owned by this function because GlobalLock failed and SetClipboardData was not called.
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
        return Err(format!("GlobalLock({format}) returned null"));
    }
    // SAFETY: locked is non-null and points to at least bytes.len() writable bytes from GlobalAlloc, non-overlapping with bytes, and hmem is unlocked right after.
    unsafe {
        if !bytes.is_empty() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), locked.cast::<u8>(), bytes.len());
        }
        let _ = GlobalUnlock(hmem);
    }
    // SAFETY: the clipboard is open by the caller and hmem is an unlocked moveable HGLOBAL whose ownership transfers to Windows on success.
    let set_res = unsafe { SetClipboardData(format, Some(HANDLE(hmem.0))) };
    if let Err(e) = set_res {
        // SAFETY: SetClipboardData failed, so ownership of hmem remained with us and must be freed once.
        unsafe {
            let _ = GlobalFree(Some(hmem));
        }
        return Err(format!("SetClipboardData({format}): {e}"));
    }
    Ok(())
}

fn with_excluded_clipboard(put: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    let mut last_err = None;
    let mut opened = false;
    for attempt in 0..5 {
        // SAFETY: OpenClipboard(None) associates the open clipboard with the current task and is paired with CloseClipboard below.
        match unsafe { OpenClipboard(None) } {
            Ok(()) => {
                opened = true;
                break;
            }
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < 5 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        }
    }
    if !opened {
        let msg = last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".to_string());
        return Err(format!("OpenClipboard: {msg}"));
    }

    // SAFETY: the clipboard is open on this thread from OpenClipboard above.
    if let Err(e) = unsafe { EmptyClipboard() } {
        // SAFETY: closes the clipboard opened above before returning the error.
        unsafe {
            let _ = CloseClipboard();
        }
        return Err(format!("EmptyClipboard: {e}"));
    }

    // PRIVACY: mark copied BetterRecall data excluded from monitors, clipboard history, and cloud sync before placing any content.
    let res = (|| -> Result<(), String> {
        let zero_dword = 0u32.to_le_bytes();

        // SAFETY: static NUL-terminated UTF-16 format name literal passed to RegisterClipboardFormatW.
        let fmt_exclude =
            unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        if fmt_exclude == 0 {
            return Err(
                "RegisterClipboardFormatW(ExcludeClipboardContentFromMonitorProcessing) failed"
                    .into(),
            );
        }
        set_clipboard_bytes(fmt_exclude, &zero_dword)?;

        // SAFETY: static NUL-terminated UTF-16 format name literal passed to RegisterClipboardFormatW.
        let fmt_history = unsafe { RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")) };
        if fmt_history == 0 {
            return Err("RegisterClipboardFormatW(CanIncludeInClipboardHistory) failed".into());
        }
        set_clipboard_bytes(fmt_history, &zero_dword)?;

        // SAFETY: static NUL-terminated UTF-16 format name literal passed to RegisterClipboardFormatW.
        let fmt_cloud = unsafe { RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")) };
        if fmt_cloud == 0 {
            return Err("RegisterClipboardFormatW(CanUploadToCloudClipboard) failed".into());
        }
        set_clipboard_bytes(fmt_cloud, &zero_dword)?;

        put()
    })();

    // PRIVACY: fail closed by emptying the clipboard if any exclusion marker or payload write failed.
    if res.is_err() {
        // SAFETY: the clipboard is still open on this thread from OpenClipboard above.
        unsafe {
            let _ = EmptyClipboard();
        }
    }
    // SAFETY: pairs with the successful OpenClipboard call above.
    unsafe {
        let _ = CloseClipboard();
    }
    res
}

pub fn copy_text_excluded(text: &str) -> Result<(), String> {
    with_excluded_clipboard(|| {
        let utf16: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        // SAFETY: utf16 is an initialized contiguous Vec<u16> of utf16.len() * 2 bytes, borrowed read-only for the call.
        let text_bytes =
            unsafe { std::slice::from_raw_parts(utf16.as_ptr().cast::<u8>(), utf16.len() * 2) };
        set_clipboard_bytes(u32::from(CF_UNICODETEXT.0), text_bytes)
    })
}

const SECRET_STAYS: std::time::Duration = std::time::Duration::from_secs(60);
static SECRET: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

// PRIVACY: a copied password leaves the clipboard after a minute, unless something else was copied meanwhile.
pub fn copy_secret(text: &str) -> Result<(), String> {
    copy_text_excluded(text)?;
    // SAFETY: GetClipboardSequenceNumber has no preconditions.
    let ours = unsafe { GetClipboardSequenceNumber() };
    SECRET.store(ours, std::sync::atomic::Ordering::Release);
    let _ = std::thread::Builder::new().name("clipboard".into()).spawn(move || {
        std::thread::sleep(SECRET_STAYS);
        clear_copy(ours, 50);
    });
    Ok(())
}

// PRIVACY: the clearing thread ends with this process, so the process does it itself when it ends first.
pub fn clear_secret() {
    match SECRET.load(std::sync::atomic::Ordering::Acquire) {
        0 => {}
        ours => clear_copy(ours, 3),
    }
}

fn clear_copy(ours: u32, tries: usize) {
    if cfg!(test) {
        return;
    }
    for _ in 0..tries {
        // SAFETY: the clipboard is opened, emptied only when nobody wrote to it since, and closed on the same thread.
        unsafe {
            if GetClipboardSequenceNumber() != ours {
                return;
            }
            if OpenClipboard(None).is_ok() {
                if GetClipboardSequenceNumber() == ours {
                    let _ = EmptyClipboard();
                }
                let _ = CloseClipboard();
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

pub fn copy_png_excluded(png_bytes: &[u8]) -> Result<(), String> {
    with_excluded_clipboard(|| {
        // SAFETY: static NUL-terminated UTF-16 format name literal passed to RegisterClipboardFormatW.
        let fmt_png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        if fmt_png == 0 {
            return Err("RegisterClipboardFormatW(PNG) failed".into());
        }
        set_clipboard_bytes(fmt_png, png_bytes)
    })
}
