// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Windows Hello via WinRT `Windows.Security.Credentials.UI.UserConsentVerifier` and
//! `IUserConsentVerifierInterop::RequestVerificationForWindowAsync` for HWND-owned prompts.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Security::Credentials::UI::{
    UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::WinRT::{
    RO_INIT_MULTITHREADED, RoGetActivationFactory, RoInitialize, RoUninitialize,
};
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface};
use windows_future::{AsyncStatus, IAsyncInfo, IAsyncOperation};

use crate::log::Log;
use crate::win32;

const CLASS_NAME: &str = "Windows.Security.Credentials.UI.UserConsentVerifier";
const IID_INTEROP: GUID = GUID::from_u128(0x39E050C3_4E74_441A_8DC0_B81104DF949C);
const IASYNC_OP_PIID: &str = "{9fc2b0bb-e446-44e2-aa61-9cab8f636af2}";
const WINRT_PARAM_NS: u128 = 0x11f47ad5_7b73_42c0_abae_878b1e16adee;

/// Mapped result of a Windows Hello availability check or verification prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelloVerifyResult {
    Verified,
    DeviceNotPresent,
    NotConfiguredForUser,
    DisabledByPolicy,
    DeviceBusy,
    RetriesExhausted,
    Canceled,
    TimedOut,
    Error,
}

impl HelloVerifyResult {
    pub fn is_verified(self) -> bool {
        self == Self::Verified
    }

    /// True when Windows Hello cannot be used on this PC / session and password fallback applies.
    pub fn is_unavailable(self) -> bool {
        matches!(
            self,
            Self::DeviceNotPresent | Self::NotConfiguredForUser | Self::DisabledByPolicy
        )
    }

    /// User-facing status/error text for each Windows Hello verification outcome.
    pub fn error_text(self) -> Option<&'static str> {
        match self {
            Self::Verified => None,
            Self::DeviceNotPresent | Self::NotConfiguredForUser => {
                Some("Windows Hello is not set up.")
            }
            Self::DisabledByPolicy => Some("Windows Hello is disabled by policy."),
            Self::DeviceBusy => Some("Windows Hello is busy. Try again."),
            Self::RetriesExhausted => Some("Too many Windows Hello attempts. Try again later."),
            Self::Canceled => Some("Unlock cancelled."),
            Self::TimedOut => Some("Windows Hello timed out. Try again."),
            Self::Error => Some("Unlock cancelled."),
        }
    }
}

pub struct HelloInterop;

impl HelloInterop {
    /// Maximum time to wait for a Windows Hello prompt before cancelling it (2 minutes).
    pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(120);

    /// IID of `IAsyncOperation<UserConsentVerificationResult>` (parameterized WinRT interface IID).
    pub fn iid_async_op_result() -> GUID {
        Self::parameterized_iid(&format!(
            "pinterface({IASYNC_OP_PIID};enum(Windows.Security.Credentials.UI.UserConsentVerificationResult;i4))"
        ))
    }

    /// WinRT parameterized IID: SHA-1 over the WinRT namespace GUID and the type signature, UUID v5.
    pub fn parameterized_iid(signature: &str) -> GUID {
        let mut data = Vec::with_capacity(16 + signature.len());
        data.extend_from_slice(&WINRT_PARAM_NS.to_be_bytes());
        data.extend_from_slice(signature.as_bytes());
        let mut hash = win32::sha1(&data);
        hash[6] = (hash[6] & 0x0F) | 0x50;
        hash[8] = (hash[8] & 0x3F) | 0x80;
        let mut guid_bytes = [0u8; 16];
        guid_bytes.copy_from_slice(&hash[..16]);
        GUID::from_u128(u128::from_be_bytes(guid_bytes))
    }

    /// Probes `UserConsentVerifier` availability without opening a prompt.
    pub fn check_availability_detailed() -> HelloVerifyResult {
        run_mta_value(HelloVerifyResult::Error, || {
            let Ok(op) = UserConsentVerifier::CheckAvailabilityAsync() else {
                return HelloVerifyResult::Error;
            };
            match op.join() {
                Ok(UserConsentVerifierAvailability::Available) => HelloVerifyResult::Verified,
                Ok(UserConsentVerifierAvailability::DeviceNotPresent) => {
                    HelloVerifyResult::DeviceNotPresent
                }
                Ok(UserConsentVerifierAvailability::NotConfiguredForUser) => {
                    HelloVerifyResult::NotConfiguredForUser
                }
                Ok(UserConsentVerifierAvailability::DisabledByPolicy) => {
                    HelloVerifyResult::DisabledByPolicy
                }
                Ok(UserConsentVerifierAvailability::DeviceBusy) => HelloVerifyResult::DeviceBusy,
                _ => HelloVerifyResult::Error,
            }
        })
    }

    /// True when `UserConsentVerifier` reports `Available`. False on any failure. Never opens a prompt.
    pub fn check_available() -> bool {
        Self::check_availability_detailed() == HelloVerifyResult::Verified
    }

    /// Shows the Windows Hello prompt owned by `hwnd` (or unowned when `hwnd == 0`).
    /// Returns `true` only for `Verified`. False when unavailable, cancelled, timed out, or on error.
    pub fn verify(hwnd: isize, message: &str, cancel: Option<&AtomicBool>) -> bool {
        Self::verify_detailed(hwnd, message, cancel).is_verified()
    }

    /// Shows the Windows Hello prompt owned by `hwnd` (or unowned when `hwnd == 0`) with a 2-minute timeout,
    /// returning the mapped `UserConsentVerificationResult`.
    pub fn verify_detailed(
        hwnd: isize,
        message: &str,
        cancel: Option<&AtomicBool>,
    ) -> HelloVerifyResult {
        Self::verify_detailed_with_timeout(hwnd, message, cancel, Self::VERIFY_TIMEOUT)
    }

    /// Same as [`Self::verify_detailed`] with an explicit timeout.
    pub fn verify_detailed_with_timeout(
        hwnd: isize,
        message: &str,
        cancel: Option<&AtomicBool>,
        timeout: Duration,
    ) -> HelloVerifyResult {
        let msg = message.to_string();
        let cancelled_ptr = cancel.map(|c| c as *const AtomicBool as usize);
        run_mta_value(HelloVerifyResult::Error, move || {
            let hmsg = HSTRING::from(msg.as_str());
            let op: IAsyncOperation<UserConsentVerificationResult> = if hwnd != 0 {
                let Some(op) = request_for_window(hwnd, &hmsg) else {
                    return HelloVerifyResult::Error;
                };
                op
            } else {
                match UserConsentVerifier::RequestVerificationAsync(&hmsg) {
                    Ok(op) => op,
                    Err(e) => {
                        Log::warn(&format!(
                            "Hello RequestVerificationAsync failed 0x{:08X}",
                            e.code().0 as u32
                        ));
                        return HelloVerifyResult::Error;
                    }
                }
            };
            wait_result(&op, cancelled_ptr, timeout)
        })
    }
}

struct RoGuard {
    should_uninit: bool,
}

impl RoGuard {
    fn init_mta() -> Option<Self> {
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Some(Self {
                should_uninit: true,
            }),
            Err(e) if e.code() == RPC_E_CHANGED_MODE => Some(Self {
                should_uninit: false,
            }),
            Err(e) => {
                Log::warn(&format!("RoInitialize failed 0x{:08X}", e.code().0 as u32));
                None
            }
        }
    }
}

impl Drop for RoGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { RoUninitialize() };
        }
    }
}

fn run_mta_value<T, F>(fallback: T, body: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let err_val = std::sync::Mutex::new(Some(fallback));
    let spawned = thread::Builder::new()
        .name("BetterRecall.Hello".to_string())
        .spawn(move || {
            let Some(_ro) = RoGuard::init_mta() else {
                return None;
            };
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
                Ok(v) => Some(v),
                Err(_) => {
                    Log::warn("Hello call failed");
                    None
                }
            }
        });
    spawned
        .ok()
        .and_then(|h| h.join().ok())
        .flatten()
        .unwrap_or_else(|| err_val.into_inner().unwrap().unwrap())
}

#[cfg(test)]
fn run_mta<F>(body: F) -> bool
where
    F: FnOnce() -> bool + Send + 'static,
{
    run_mta_value(false, body)
}

fn request_for_window(
    hwnd: isize,
    message: &HSTRING,
) -> Option<IAsyncOperation<UserConsentVerificationResult>> {
    let class_id = HSTRING::from(CLASS_NAME);
    let factory: IUnknown = unsafe { RoGetActivationFactory(&class_id) }.ok()?;
    let mut interop_raw: *mut c_void = std::ptr::null_mut();
    let qi_hr = unsafe { factory.query(&IID_INTEROP, &mut interop_raw) };
    if qi_hr.is_err() || interop_raw.is_null() {
        return None;
    }
    let _interop_guard = unsafe { IUnknown::from_raw(interop_raw) };

    type RequestForWindowFn = unsafe extern "system" fn(
        this: *mut c_void,
        app_window: isize,
        message: *mut c_void,
        riid: *const GUID,
        async_operation: *mut *mut c_void,
    ) -> HRESULT;

    let riid = HelloInterop::iid_async_op_result();
    let mut op_raw: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        let vtable = *(interop_raw as *const *const *const c_void);
        let func: RequestForWindowFn = std::mem::transmute(*vtable.add(6));
        func(
            interop_raw,
            hwnd,
            std::mem::transmute_copy(message),
            &riid,
            &mut op_raw,
        )
    };
    if hr.is_err() || op_raw.is_null() {
        Log::warn(&format!(
            "Hello RequestVerificationForWindowAsync failed 0x{:08X}",
            hr.0 as u32
        ));
        return None;
    }
    Some(unsafe { IAsyncOperation::from_raw(op_raw) })
}

pub(crate) fn map_winrt_result(r: UserConsentVerificationResult) -> HelloVerifyResult {
    match r {
        UserConsentVerificationResult::Verified => HelloVerifyResult::Verified,
        UserConsentVerificationResult::DeviceNotPresent => HelloVerifyResult::DeviceNotPresent,
        UserConsentVerificationResult::NotConfiguredForUser => {
            HelloVerifyResult::NotConfiguredForUser
        }
        UserConsentVerificationResult::DisabledByPolicy => HelloVerifyResult::DisabledByPolicy,
        UserConsentVerificationResult::DeviceBusy => HelloVerifyResult::DeviceBusy,
        UserConsentVerificationResult::RetriesExhausted => HelloVerifyResult::RetriesExhausted,
        UserConsentVerificationResult::Canceled => HelloVerifyResult::Canceled,
        _ => HelloVerifyResult::Error,
    }
}

fn wait_result(
    op: &IAsyncOperation<UserConsentVerificationResult>,
    cancelled_ptr: Option<usize>,
    timeout: Duration,
) -> HelloVerifyResult {
    let Ok(info) = op.cast::<IAsyncInfo>() else {
        return HelloVerifyResult::Error;
    };
    let deadline = Instant::now() + timeout;
    loop {
        let Ok(status) = info.Status() else {
            return HelloVerifyResult::Error;
        };
        if status == AsyncStatus::Completed {
            break;
        }
        if status == AsyncStatus::Canceled {
            return HelloVerifyResult::Canceled;
        }
        if status == AsyncStatus::Error {
            return HelloVerifyResult::Error;
        }
        if let Some(ptr) = cancelled_ptr {
            // SAFETY: caller awaits `run_mta_value` thread join before `cancel` reference expires.
            let flag = unsafe { &*(ptr as *const AtomicBool) };
            if flag.load(Ordering::Relaxed) {
                let _ = info.Cancel();
                return HelloVerifyResult::Canceled;
            }
        }
        if Instant::now() >= deadline {
            let _ = info.Cancel();
            Log::warn("Hello prompt timed out");
            return HelloVerifyResult::TimedOut;
        }
        thread::sleep(Duration::from_millis(50));
    }
    op.GetResults()
        .map(map_winrt_result)
        .unwrap_or(HelloVerifyResult::Error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_mta_balances_ro_initialize_and_handles_panic_s4_19() {
        assert!(run_mta(|| {
            // Inside run_mta, the thread is already initialized as MTA; a nested
            // RoInitialize(RO_INIT_MULTITHREADED) succeeds and must be balanced.
            let nested = RoGuard::init_mta().expect("nested MTA init");
            assert!(nested.should_uninit);
            drop(nested);
            true
        }));
        assert!(!run_mta(|| panic!("simulated winrt panic")));
    }
}
