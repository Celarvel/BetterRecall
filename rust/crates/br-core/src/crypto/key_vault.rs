// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use aes_gcm::aead::AeadInPlace;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, Tag};
use argon2::{Algorithm, Argon2, Params, Version};
use br_contracts::{DataPaths, PipeNames, Settings, full_path};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::crypto::{
    CryptoError, HelloInterop, HelloVerifyResult, SecureKey, UnlockPassword, tpm_seal,
};
use crate::log::Log;
use crate::win32;

type SettingsFn = Arc<dyn Fn() -> Settings + Send + Sync>;
type ClockFn = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;
type SidFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Injectable TPM key provider (real Win32 NCrypt PCP in production, fake in unit tests).
pub trait TpmProvider: Send + Sync {
    fn provider_available(&self) -> bool;
    fn ensure_key(&self, name: &str) -> Result<(), i32>;
    fn encrypt(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>, i32>;
    fn decrypt(&self, name: &str, wrapped: &[u8]) -> Result<Vec<u8>, i32>;
    fn delete_key(&self, name: &str) -> Result<(), i32>;
    /// 0.4.5: true when the data key can be sealed in the TPM (TBS opens, storage key answers).
    fn seal_available(&self) -> bool {
        false
    }
    /// 0.4.5: seals `plain` as a TPM 2.0 sealed data object; returns the blob for the key file.
    fn seal(&self, _plain: &[u8]) -> Result<Vec<u8>, i32> {
        Err(win32::NTE_BAD_KEYSET)
    }
    /// 0.4.5: loads and unseals a blob from [`Self::seal`].
    fn unseal(&self, _blob: &[u8]) -> Result<Vec<u8>, i32> {
        Err(win32::NTE_BAD_KEYSET)
    }
}

/// Real Windows TPM implementation: Platform Crypto Provider RSA key (mode 1, before 0.4.5) and
/// TBS sealed data object (mode 4).
pub struct Win32TpmProvider;

impl TpmProvider for Win32TpmProvider {
    fn provider_available(&self) -> bool {
        win32::tpm_provider_available()
    }
    fn ensure_key(&self, name: &str) -> Result<(), i32> {
        win32::tpm_ensure_key(name)
    }
    fn encrypt(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>, i32> {
        win32::tpm_encrypt_oaep_sha1(name, plain)
    }
    fn decrypt(&self, name: &str, wrapped: &[u8]) -> Result<Vec<u8>, i32> {
        win32::tpm_decrypt_oaep_sha1(name, wrapped)
    }
    fn delete_key(&self, name: &str) -> Result<(), i32> {
        win32::tpm_delete_key(name)
    }
    fn seal_available(&self) -> bool {
        tpm_seal::tbs::available()
    }
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, i32> {
        tpm_seal::tbs::seal(plain)
    }
    fn unseal(&self, blob: &[u8]) -> Result<Vec<u8>, i32> {
        tpm_seal::tbs::unseal(blob)
    }
}

/// Injectable DPAPI provider (real Win32 DPAPI in production, fake in unit tests).
pub trait DpapiProvider: Send + Sync {
    fn protect(&self, data: &[u8], description: &str) -> Result<Vec<u8>, u32>;
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, u32>;
}

/// Real Windows CurrentUser DPAPI implementation.
pub struct Win32DpapiProvider;

impl DpapiProvider for Win32DpapiProvider {
    fn protect(&self, data: &[u8], description: &str) -> Result<Vec<u8>, u32> {
        win32::dpapi_protect(data, description)
    }
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, u32> {
        win32::dpapi_unprotect(blob)
    }
}

/// Injectable Windows Hello consent provider (real WinRT `UserConsentVerifier` in production).
pub trait HelloProvider: Send + Sync {
    fn check_availability(&self) -> HelloVerifyResult;
    fn verify(&self, hwnd: isize, message: &str, cancel: Option<&AtomicBool>) -> HelloVerifyResult;
}

/// Real WinRT Windows Hello provider.
pub struct Win32HelloProvider;

impl HelloProvider for Win32HelloProvider {
    fn check_availability(&self) -> HelloVerifyResult {
        HelloInterop::check_availability_detailed()
    }
    fn verify(&self, hwnd: isize, message: &str, cancel: Option<&AtomicBool>) -> HelloVerifyResult {
        HelloInterop::verify_detailed(hwnd, message, cancel)
    }
}

struct FixedHelloProvider {
    available: AtomicBool,
}

impl FixedHelloProvider {
    fn new(available: bool) -> Self {
        Self {
            available: AtomicBool::new(available),
        }
    }
}

impl HelloProvider for FixedHelloProvider {
    fn check_availability(&self) -> HelloVerifyResult {
        if self.available.load(Ordering::Acquire) {
            HelloVerifyResult::Verified
        } else {
            HelloVerifyResult::NotConfiguredForUser
        }
    }
    fn verify(&self, _hwnd: isize, _message: &str, _cancel: Option<&AtomicBool>) -> HelloVerifyResult {
        if self.available.load(Ordering::Acquire) {
            HelloVerifyResult::Verified
        } else {
            HelloVerifyResult::NotConfiguredForUser
        }
    }
}

/// Random 256-bit data key, wrapped in `keys\datakey.bin` by one of three modes:
/// `tpm` (0.4.5: TPM 2.0 sealed data object under the Windows storage key, file mode byte 4;
/// before: RSA-2048, non-exportable, Microsoft Platform Crypto Provider, OAEP-SHA1, mode byte 1,
/// resealed at the next load),
/// `passphrase` (Argon2id 64 MiB, 3 passes, 4 lanes, AES-256-GCM wrap), or `dpapi` (CurrentUser).
/// File layout: `"BRK1"`, mode byte (`1`/`2`/`3`/`4`), mode payload.
pub struct KeyVault {
    key_file: PathBuf,
    recovery_file: PathBuf,
    owner_file: PathBuf,
    throttle_file: PathBuf,
    home: PathBuf,
    settings: SettingsFn,
    tpm_key_name: String,
    gate: Mutex<VaultState>,
    loaded_cv: Condvar,
    hello_available: Arc<AtomicBool>,
    hello_checked: Arc<AtomicBool>,
    tpm_key_at_risk: AtomicBool,
    dpapi_fallback_notice: AtomicBool,
    wrong_account: AtomicBool,
    tpm: Mutex<Arc<dyn TpmProvider>>,
    dpapi: Mutex<Arc<dyn DpapiProvider>>,
    hello: Mutex<Arc<dyn HelloProvider>>,
    sid_fn: Mutex<SidFn>,
    keylost_retry_delay: Mutex<Duration>,
    hello_retry_delay: Mutex<Duration>,
    argon_override: Mutex<Option<(i32, i32, i32)>>,
}

struct VaultState {
    key: Option<SecureKey>,
    file_mode: Option<&'static str>,
    loaded_gen: u64,
    pass_failures: i32,
    pass_locked_until_ms: i64,
    tpm_transient_attempts: u32,
    /// S4-3: destroy_key could not shred the key file (held open by AV/backup).
    /// The old wrap must never be loaded again; retry the shred before any load.
    doomed: bool,
    now: ClockFn,
}

#[derive(Clone)]
struct RecoveryRecord {
    mem_kib: i32,
    passes: i32,
    lanes: i32,
    salt: [u8; 16],
    nonce: [u8; 12],
    ct: [u8; 32],
    tag: [u8; 16],
    failures: i32,
    locked_until_ms: i64,
}

enum UnwrapTpmErr {
    Transient(i32),
    Permanent(i32),
    Damaged(String),
}

impl KeyVault {
    const MODE_INVALID: &'static str = "invalid";
    /// C5: the key file exists but could not be read (sharing violation, access denied, AV scan).
    /// Re-read on the next use; never reported as a lost key.
    const MODE_UNREADABLE: &'static str = "unreadable";
    pub const MODE_TPM: &'static str = "tpm";
    pub const MODE_PASSPHRASE: &'static str = "passphrase";
    pub const MODE_DPAPI: &'static str = "dpapi";

    pub const TPM_PROVIDER: &'static str = "Microsoft Platform Crypto Provider";
    pub const LEGACY_TPM_KEY_NAME: &'static str = "BetterRecall.DataKeyWrap";
    /// Maximum consecutive transient TPM unwrap attempts before declaring `keylost` (5 tries ~2.5 min).
    pub const TPM_TRANSIENT_MAX_RETRIES: u32 = 5;
    /// Message reported when `keys\owner.sid` belongs to a different Windows account.
    pub const ERR_WRONG_ACCOUNT: &'static str =
        "This BetterRecall data belongs to another Windows account.";

    const MAGIC: [u8; 4] = *b"BRK1";
    /// 0.4.5: key file mode byte of a TPM sealed data key (mode name stays `tpm`).
    const SEALED_BYTE: u8 = 4;
    const RECOVERY_MAGIC: [u8; 4] = *b"BRR1";
    const RECOVERY_FILE_LEN: usize = 4 + 12 + 16 + 12 + 32 + 16 + 4 + 8;
    const THROTTLE_MAGIC: [u8; 4] = *b"BRT1";
    const THROTTLE_FILE_LEN: usize = 4 + 4 + 8;
    /// 32-character unambiguous base32 alphabet (no 0, 1, I, O).
    const RECOVERY_ALPHABET: &'static [u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    const RECOVERY_GROUPS: usize = 6;
    const RECOVERY_GROUP_LEN: usize = 5;

    const ARGON_MEMORY_KIB: i32 = 65_536;
    const ARGON_PASSES: i32 = 3;
    const ARGON_LANES: i32 = 4;
    const PASSPHRASE_PAYLOAD: usize = 12 + 16 + 12 + 32 + 16;

    pub const PASSPHRASE_MIN_LENGTH: usize = 8;
    pub const PASSPHRASE_MAX_LENGTH: usize = 1024;

    pub fn new(
        home: &Path,
        settings: impl Fn() -> Settings + Send + Sync + 'static,
        tpm_key_name: Option<String>,
        probe_hello: bool,
    ) -> Self {
        let key_file = DataPaths::key_file(home);
        let recovery_file = DataPaths::recovery_key_file(home);
        let owner_file = DataPaths::key_owner_file(home);
        let throttle_file = DataPaths::passphrase_throttle_file(home);
        let tpm_name = tpm_key_name.unwrap_or_else(|| Self::tpm_key_name_for(home));
        let file_mode = mode_from_read(read_file_mode(&key_file));
        let (pass_failures, pass_locked_until_ms) =
            read_pass_throttle(&throttle_file).unwrap_or((0, 0));
        let hello_available = Arc::new(AtomicBool::new(false));
        let hello_checked = Arc::new(AtomicBool::new(!probe_hello));
        let hello_provider: Arc<dyn HelloProvider> = if probe_hello {
            Arc::new(Win32HelloProvider)
        } else {
            Arc::new(FixedHelloProvider::new(false))
        };
        let hello_retry_delay = Duration::from_secs(3);
        if probe_hello {
            let avail = hello_available.clone();
            let checked = hello_checked.clone();
            let hp = hello_provider.clone();
            let _ = thread::Builder::new()
                .name("BetterRecall.HelloProbe".to_string())
                .spawn(move || {
                    let mut ok = hp.check_availability().is_verified();
                    if !ok {
                        // Hello service may start slightly after logon autostart: retry once.
                        thread::sleep(hello_retry_delay);
                        ok = hp.check_availability().is_verified();
                    }
                    avail.store(ok, Ordering::Release);
                    checked.store(true, Ordering::Release);
                });
        }
        Self {
            key_file,
            recovery_file,
            owner_file,
            throttle_file,
            home: home.to_path_buf(),
            settings: Arc::new(settings),
            tpm_key_name: tpm_name,
            gate: Mutex::new(VaultState {
                key: None,
                file_mode,
                loaded_gen: 0,
                pass_failures,
                pass_locked_until_ms,
                tpm_transient_attempts: 0,
                doomed: false,
                now: Arc::new(Utc::now),
            }),
            loaded_cv: Condvar::new(),
            hello_available,
            hello_checked,
            tpm_key_at_risk: AtomicBool::new(false),
            dpapi_fallback_notice: AtomicBool::new(false),
            wrong_account: AtomicBool::new(false),
            tpm: Mutex::new(Arc::new(Win32TpmProvider)),
            dpapi: Mutex::new(Arc::new(Win32DpapiProvider)),
            hello: Mutex::new(hello_provider),
            sid_fn: Mutex::new(Arc::new(|| PipeNames::user_sid().ok())),
            keylost_retry_delay: Mutex::new(Duration::from_millis(500)),
            hello_retry_delay: Mutex::new(hello_retry_delay),
            argon_override: Mutex::new(None),
        }
    }

    /// Formats the user-facing TPM `keylost` message with the HRESULT code.
    pub fn tpm_key_lost_message(hr: i32) -> String {
        format!(
            "The TPM no longer has the key that protects your data (code 0x{:08X}).",
            hr as u32
        )
    }

    /// Sets the clock used by passphrase and recovery-code rate limiting (tests).
    pub fn set_now_for_test(&self, now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) {
        self.gate.lock().expect("vault gate").now = Arc::new(now);
    }

    /// Sets Windows Hello availability for tests built with `probe_hello = false`.
    pub fn set_hello_available_for_test(&self, available: bool) {
        *self.hello.lock().unwrap_or_else(|e| e.into_inner()) =
            Arc::new(FixedHelloProvider::new(available));
        self.hello_available.store(available, Ordering::Release);
        self.hello_checked.store(true, Ordering::Release);
    }

    /// Installs a custom [`TpmProvider`] (tests).
    pub fn set_tpm_provider_for_test(&self, provider: Arc<dyn TpmProvider>) {
        *self.tpm.lock().unwrap_or_else(|e| e.into_inner()) = provider;
    }

    /// Installs a custom [`DpapiProvider`] (tests).
    pub fn set_dpapi_provider_for_test(&self, provider: Arc<dyn DpapiProvider>) {
        *self.dpapi.lock().unwrap_or_else(|e| e.into_inner()) = provider;
    }

    /// Installs a custom [`HelloProvider`] (tests).
    pub fn set_hello_provider_for_test(&self, provider: Arc<dyn HelloProvider>) {
        *self.hello.lock().unwrap_or_else(|e| e.into_inner()) = provider;
    }

    /// Overrides the current Windows user SID provider (tests).
    pub fn set_sid_provider_for_test(
        &self,
        sid: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) {
        *self.sid_fn.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(sid);
    }

    /// Overrides the delay before retrying a permanent unwrap failure (tests).
    pub fn set_keylost_retry_delay_for_test(&self, delay: Duration) {
        *self
            .keylost_retry_delay
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = delay;
    }

    /// Overrides the delay before retrying a failed logon Hello probe (tests).
    pub fn set_hello_retry_delay_for_test(&self, delay: Duration) {
        *self
            .hello_retry_delay
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = delay;
    }

    /// Overrides Argon2id parameters for fast unit tests.
    pub fn set_argon_params_for_test(&self, mem_kib: i32, passes: i32, lanes: i32) {
        *self
            .argon_override
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((mem_kib, passes, lanes));
    }

    fn tpm_provider(&self) -> Arc<dyn TpmProvider> {
        self.tpm.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn dpapi_provider(&self) -> Arc<dyn DpapiProvider> {
        self.dpapi.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn hello_provider(&self) -> Arc<dyn HelloProvider> {
        self.hello.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn current_sid(&self) -> Option<String> {
        let f = self
            .sid_fn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        f()
    }

    fn argon_params(&self) -> (i32, i32, i32) {
        self.argon_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or((Self::ARGON_MEMORY_KIB, Self::ARGON_PASSES, Self::ARGON_LANES))
    }

    pub fn hello_available(&self) -> bool {
        self.hello_available.load(Ordering::Acquire)
    }

    pub fn hello_checked(&self) -> bool {
        self.hello_checked.load(Ordering::Acquire)
    }

    /// Marks Windows Hello as unavailable immediately (e.g. when a prompt reports unavailable).
    pub fn set_hello_unavailable(&self) {
        self.hello_available.store(false, Ordering::Release);
        self.hello_checked.store(true, Ordering::Release);
    }

    /// Re-probes Windows Hello availability synchronously and updates cached state.
    pub fn reprobe_hello_detailed(&self) -> HelloVerifyResult {
        let res = self.hello_provider().check_availability();
        self.hello_available
            .store(res.is_verified(), Ordering::Release);
        self.hello_checked.store(true, Ordering::Release);
        res
    }

    /// Re-probes Windows Hello availability synchronously.
    pub fn reprobe_hello(&self) -> bool {
        self.reprobe_hello_detailed().is_verified()
    }

    /// Runs the logon probe sequence: probe once, and on failure wait `hello_retry_delay` and retry once.
    pub fn probe_hello_with_logon_retry(&self) -> bool {
        let hp = self.hello_provider();
        let mut ok = hp.check_availability().is_verified();
        if !ok {
            let delay = *self
                .hello_retry_delay
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            ok = hp.check_availability().is_verified();
        }
        self.hello_available.store(ok, Ordering::Release);
        self.hello_checked.store(true, Ordering::Release);
        ok
    }

    /// Re-probes Windows Hello on a background thread (safe to call from Win32 message loops).
    pub fn reprobe_hello_async(
        self: &Arc<Self>,
        on_done: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    ) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.HelloReprobe".to_string())
            .spawn(move || {
                let avail = me.reprobe_hello();
                if let Some(cb) = on_done {
                    cb(avail);
                }
            });
    }

    /// True when the daily/startup TPM round-trip check failed while the data key is still in RAM.
    pub fn tpm_key_at_risk(&self) -> bool {
        self.tpm_key_at_risk.load(Ordering::Acquire)
    }

    /// True once when `keyProtection: auto` fell back to DPAPI at first-run key creation.
    pub fn dpapi_fallback_notice(&self) -> bool {
        self.dpapi_fallback_notice.load(Ordering::Acquire)
    }

    /// Clears the one-time DPAPI fallback notice after the user dismisses it.
    pub fn dismiss_dpapi_fallback_notice(&self) {
        self.dpapi_fallback_notice.store(false, Ordering::Release);
    }

    /// True when the last key load failed because `keys\owner.sid` belongs to another Windows account.
    pub fn wrong_account(&self) -> bool {
        self.wrong_account.load(Ordering::Acquire)
    }

    /// Mode of the key file when it exists, else the mode a new key would use.
    pub fn protection(&self) -> &'static str {
        let mut st = self.gate.lock().expect("vault gate");
        let _ = self.refresh_unreadable_locked(&mut st);
        st.file_mode.unwrap_or_else(|| {
            self.resolve_new_mode(&(self.settings)().security.key_protection, false)
        })
    }

    pub fn key_loaded(&self) -> bool {
        self.gate.lock().expect("vault gate").key.is_some()
    }

    /// Blocks until the data key is loaded (or `destroy_key` wakes waiters) or `timeout` elapses.
    pub fn wait_loaded(&self, timeout: Duration) -> bool {
        let mut st = self.gate.lock().expect("vault gate");
        if st.key.is_some() {
            return true;
        }
        let start_gen = st.loaded_gen;
        let res = self
            .loaded_cv
            .wait_timeout_while(st, timeout, |s| s.key.is_none() && s.loaded_gen == start_gen);
        match res {
            Ok((guard, _)) => {
                st = guard;
                st.key.is_some()
            }
            Err(_) => false,
        }
    }

    /// True when the key file is passphrase-wrapped, or no key exists and passphrase mode is configured.
    pub fn needs_passphrase(&self) -> bool {
        let mut st = self.gate.lock().expect("vault gate");
        if st.key.is_some() {
            return false;
        }
        if self.refresh_unreadable_locked(&mut st).is_err() {
            return false;
        }
        if st.file_mode.is_none() && self.data_exists() {
            return false;
        }
        let effective = st.file_mode.or_else(|| {
            if (self.settings)().security.key_protection == Self::MODE_PASSPHRASE {
                Some(Self::MODE_PASSPHRASE)
            } else {
                None
            }
        });
        effective == Some(Self::MODE_PASSPHRASE)
    }

    /// Seconds until the next passphrase try is accepted, `0` when tries are open.
    pub fn passphrase_retry_after_seconds(&self) -> i32 {
        let mut st = self.gate.lock().expect("vault gate");
        if cap_pass_lockout_locked(&mut st) {
            let _ = write_pass_throttle(&self.throttle_file, st.pass_failures, st.pass_locked_until_ms);
        }
        let wait_ms = st.pass_locked_until_ms - (st.now)().timestamp_millis();
        if wait_ms > 0 {
            ((wait_ms as f64) / 1000.0).ceil() as i32
        } else {
            0
        }
    }

    /// The next `unlock_with_passphrase` would set a new passphrase (create the key, or re-wrap a tpm/dpapi key).
    pub fn would_set_passphrase(&self) -> bool {
        let st = self.gate.lock().expect("vault gate");
        if st.key.is_some() {
            st.file_mode != Some(Self::MODE_PASSPHRASE)
                && (self.settings)().security.key_protection == Self::MODE_PASSPHRASE
        } else {
            st.file_mode.is_none() && !self.data_exists()
        }
    }

    /// Rule for a passphrase that creates the key or re-wraps it (B14).
    pub fn valid_new_passphrase(p: &str) -> bool {
        let len = p.encode_utf16().count();
        (Self::PASSPHRASE_MIN_LENGTH..=Self::PASSPHRASE_MAX_LENGTH).contains(&len)
            && !p.trim().is_empty()
    }

    /// TPM key name for a data folder: `"BetterRecall.DataKeyWrap."` + 16 uppercase hex of SHA-256 over full upper-case path.
    pub fn tpm_key_name_for(home: &Path) -> String {
        let full = full_path(home).unwrap_or_else(|_| home.to_path_buf());
        let trimmed = full
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_uppercase();
        let digest = Sha256::digest(trimmed.as_bytes());
        let mut hex = String::with_capacity(16);
        for &b in &digest[..8] {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02X}");
        }
        format!("{}.{hex}", Self::LEGACY_TPM_KEY_NAME)
    }

    /// The TPM key this folder may delete: only its own name, never the legacy shared name.
    pub fn owned_tpm_key(own_name: &str) -> Option<&str> {
        if own_name == Self::LEGACY_TPM_KEY_NAME {
            None
        } else {
            Some(own_name)
        }
    }

    /// TPM key name stored in a tpm-mode key file; `None` for other modes or a short file.
    pub fn tpm_name_in_file(file: &[u8]) -> Option<String> {
        if file.len() < 7 || file[..4] != Self::MAGIC || file[4] != 1 {
            return None;
        }
        let name_len = u16::from_le_bytes([file[5], file[6]]) as usize;
        if file.len() < 7 + name_len {
            return None;
        }
        String::from_utf8(file[7..7 + name_len].to_vec()).ok()
    }

    pub fn tpm_transient(hr: i32) -> bool {
        win32::tpm_transient(hr)
    }

    /// Generates a random 150-bit unambiguous Base32 recovery code formatted as
    /// `XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX`.
    pub fn generate_recovery_code() -> String {
        const TOTAL: usize = KeyVault::RECOVERY_GROUPS * KeyVault::RECOVERY_GROUP_LEN;
        let mut rand_buf = [0u8; TOTAL];
        win32::fill_random(&mut rand_buf);
        let mut out = String::with_capacity(TOTAL + Self::RECOVERY_GROUPS - 1);
        for (i, &b) in rand_buf.iter().enumerate() {
            if i > 0 && i % Self::RECOVERY_GROUP_LEN == 0 {
                out.push('-');
            }
            out.push(Self::RECOVERY_ALPHABET[(b & 0x1F) as usize] as char);
        }
        rand_buf.zeroize();
        out
    }

    /// Strips hyphens and whitespace and uppercases a recovery code for verification.
    pub fn normalize_recovery_code(input: &str) -> String {
        input
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect()
    }

    /// True when a valid recovery wrap exists in `keys\recovery.bin`.
    pub fn has_recovery_code(&self) -> bool {
        let _st = self.gate.lock().expect("vault gate");
        read_recovery_record(&self.recovery_file).is_some()
    }

    /// Seconds until the next recovery-code try is accepted, `0` when tries are open.
    pub fn recovery_retry_after_seconds(&self) -> i32 {
        let st = self.gate.lock().expect("vault gate");
        let Some(mut rec) = read_recovery_record(&self.recovery_file) else {
            return 0;
        };
        let now_ms = (st.now)().timestamp_millis();
        let cap = ((st.now)() + ChronoDuration::seconds(UnlockPassword::MAX_WAIT_SECONDS as i64))
            .timestamp_millis();
        if rec.locked_until_ms > cap {
            rec.locked_until_ms = cap;
            let _ = write_recovery_record(&self.recovery_file, &rec);
        }
        let wait_ms = rec.locked_until_ms - now_ms;
        if wait_ms > 0 {
            ((wait_ms as f64) / 1000.0).ceil() as i32
        } else {
            0
        }
    }

    /// Creates (or replaces) the optional recovery wrap `keys\recovery.bin` for the loaded data key.
    /// Returns the formatted recovery code once.
    pub fn create_recovery_code(&self) -> Result<String, CryptoError> {
        let st = self.gate.lock().expect("vault gate");
        let Some(ref key) = st.key else {
            return Err(CryptoError::InvalidState(
                "Data key not loaded.".to_string(),
            ));
        };
        let code = Self::generate_recovery_code();
        let norm = Zeroizing::new(Self::normalize_recovery_code(&code));
        let (mem_kib, passes, lanes) = self.argon_params();
        let mut salt = [0u8; 16];
        win32::fill_random(&mut salt);
        let kek = Self::argon(&norm, &salt, mem_kib, passes, lanes)?;
        let mut nonce = [0u8; 12];
        win32::fill_random(&mut nonce);
        let gcm = Aes256Gcm::new_from_slice(&kek)
            .map_err(|_| CryptoError::Cryptographic("Invalid KEK.".to_string()))?;

        let (ct_vec, tag) = key.use_key(|k| {
            let mut buf = k.to_vec();
            let tag = gcm
                .encrypt_in_place_detached(Nonce::from_slice(&nonce), b"BRR1-recovery", &mut buf)
                .map_err(|_| CryptoError::Cryptographic("Recovery wrap failed.".to_string()))?;
            Ok::<_, CryptoError>((buf, tag))
        })??;

        let mut ct = [0u8; 32];
        ct.copy_from_slice(&ct_vec);
        let mut tag_arr = [0u8; 16];
        tag_arr.copy_from_slice(tag.as_slice());

        let rec = RecoveryRecord {
            mem_kib,
            passes,
            lanes,
            salt,
            nonce,
            ct,
            tag: tag_arr,
            failures: 0,
            locked_until_ms: 0,
        };
        write_recovery_record(&self.recovery_file, &rec)?;
        Log::info("recovery code created");
        Ok(code)
    }

    /// Shreds and removes `keys\recovery.bin`.
    pub fn remove_recovery_code(&self) -> Result<(), CryptoError> {
        let _st = self.gate.lock().expect("vault gate");
        shred_file(&self.recovery_file)?;
        Log::info("recovery code removed");
        Ok(())
    }

    /// Checks a recovery code without touching the loaded key or the key file (unlock password
    /// reset). Shares the throttle and failure count with `unlock_with_recovery_code`.
    pub fn check_recovery_code(&self, code: &str) -> Result<bool, CryptoError> {
        let st = self.gate.lock().expect("vault gate");
        let now = (st.now)();
        Ok(self.recovery_unwrap_counted(now, code)?.is_some())
    }

    /// Throttled unwrap of `keys\recovery.bin`: counts and persists failures, clears them on
    /// success. `None` while throttled, for a wrong code or with no recovery file.
    fn recovery_unwrap_counted(
        &self,
        now: DateTime<Utc>,
        code: &str,
    ) -> Result<Option<SecureKey>, CryptoError> {
        let Some(mut rec) = read_recovery_record(&self.recovery_file) else {
            return Ok(None);
        };
        let now_ms = now.timestamp_millis();
        let cap = (now + ChronoDuration::seconds(UnlockPassword::MAX_WAIT_SECONDS as i64))
            .timestamp_millis();
        if rec.locked_until_ms > cap {
            rec.locked_until_ms = cap;
            let _ = write_recovery_record(&self.recovery_file, &rec);
        }
        if now_ms < rec.locked_until_ms {
            return Ok(None);
        }

        let norm = Zeroizing::new(Self::normalize_recovery_code(code));
        let iso = (self.settings)().security.memory_isolation;
        let unwrapped = if norm.is_empty() {
            None
        } else {
            unwrap_recovery_record(&rec, &norm, iso)?
        };

        let Some(key) = unwrapped else {
            rec.failures += 1;
            if rec.failures >= UnlockPassword::FREE_TRIES {
                let extra = (rec.failures - UnlockPassword::FREE_TRIES).min(5) as u32;
                let seconds = (30i64 * (1i64 << extra)).min(UnlockPassword::MAX_WAIT_SECONDS as i64);
                rec.locked_until_ms = (now + ChronoDuration::seconds(seconds)).timestamp_millis();
            } else {
                rec.locked_until_ms = 0;
            }
            let _ = write_recovery_record(&self.recovery_file, &rec);
            Log::info(&format!(
                "recovery code wrong ({} in a row)",
                rec.failures
            ));
            return Ok(None);
        };

        if rec.failures != 0 || rec.locked_until_ms != 0 {
            rec.failures = 0;
            rec.locked_until_ms = 0;
            let _ = write_recovery_record(&self.recovery_file, &rec);
        }
        Ok(Some(key))
    }

    /// Unwraps the data key using `keys\recovery.bin`, restoring access and re-wrapping with the
    /// current primary method when possible. Wrong attempts are throttled and persisted.
    pub fn unlock_with_recovery_code(&self, code: &str) -> Result<bool, CryptoError> {
        let mut st = self.gate.lock().expect("vault gate");
        let now = (st.now)();
        let Some(key) = self.recovery_unwrap_counted(now, code)? else {
            return Ok(false);
        };

        // Attempt to re-wrap under the current primary method when possible.
        let configured = (self.settings)().security.key_protection;
        let mut final_mode = st.file_mode.unwrap_or(Self::MODE_DPAPI);
        match configured.as_str() {
            Self::MODE_TPM => match self.write_wrapped(&key, Self::MODE_TPM, None) {
                Ok(()) => {
                    final_mode = Self::MODE_TPM;
                    Log::info("data key re-wrapped with tpm after recovery");
                }
                Err(e) => Log::warn_err(
                    "recovery: re-wrap to tpm failed, key kept in RAM",
                    &e.to_string(),
                ),
            },
            Self::MODE_DPAPI => match self.write_wrapped(&key, Self::MODE_DPAPI, None) {
                Ok(()) => {
                    final_mode = Self::MODE_DPAPI;
                    Log::info("data key re-wrapped with dpapi after recovery");
                }
                Err(e) => Log::warn_err(
                    "recovery: re-wrap to dpapi failed, key kept in RAM",
                    &e.to_string(),
                ),
            },
            Self::MODE_PASSPHRASE => {
                // Keep existing passphrase file if intact; cannot re-wrap without a new passphrase.
                final_mode = st.file_mode.unwrap_or(Self::MODE_PASSPHRASE);
            }
            _ => {
                // auto: try TPM first, then DPAPI.
                let tpm = self.tpm_provider();
                if tpm.ensure_key(&self.tpm_key_name).is_ok()
                    && self.write_wrapped(&key, Self::MODE_TPM, None).is_ok()
                {
                    final_mode = Self::MODE_TPM;
                    Log::info("data key re-wrapped with tpm after recovery");
                } else if self.write_wrapped(&key, Self::MODE_DPAPI, None).is_ok() {
                    final_mode = Self::MODE_DPAPI;
                    Log::info("data key re-wrapped with dpapi after recovery");
                } else {
                    Log::warn("recovery: could not re-wrap primary key file, key kept in RAM");
                }
            }
        }

        self.wrong_account.store(false, Ordering::Release);
        self.tpm_key_at_risk.store(false, Ordering::Release);
        st.tpm_transient_attempts = 0;
        self.set_loaded_locked(&mut st, key, final_mode);
        self.ensure_owner_sid_written();
        Log::info("data key unlocked with recovery code");
        Ok(true)
    }

    /// Verifies that the persisted TPM key can still unwrap `keys\datakey.bin` and matches the
    /// in-RAM data key. Sets `tpm_key_at_risk` on failure and clears it on success.
    pub fn check_tpm_health(&self) -> bool {
        let st = self.gate.lock().expect("vault gate");
        if st.key.is_none() || st.file_mode != Some(Self::MODE_TPM) {
            self.tpm_key_at_risk.store(false, Ordering::Release);
            return true;
        }
        let expected_tag = match st.key.as_ref().unwrap().derive("tpm-health-check", 32) {
            Ok(v) => v,
            Err(_) => return true,
        };
        let Ok(bytes) = fs::read(&self.key_file) else {
            self.tpm_key_at_risk.store(true, Ordering::Release);
            Log::warn("TPM health check failed: key file could not be read");
            return false;
        };
        let tpm = self.tpm_provider();
        let retry_delay = *self
            .keylost_retry_delay
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let first = unwrap_tpm(tpm.as_ref(), &bytes, false);
        let unwrapped = match first {
            Ok(k) => Ok(k),
            Err(_) => {
                if !retry_delay.is_zero() {
                    thread::sleep(retry_delay);
                }
                unwrap_tpm(tpm.as_ref(), &bytes, false)
            }
        };
        match unwrapped {
            Ok(k) => {
                let matched = k
                    .derive("tpm-health-check", 32)
                    .map(|actual| constant_time_eq(&expected_tag, &actual))
                    .unwrap_or(false);
                if matched {
                    self.tpm_key_at_risk.store(false, Ordering::Release);
                    true
                } else {
                    self.tpm_key_at_risk.store(true, Ordering::Release);
                    Log::warn("TPM health check failed: unwrapped key did not match in-RAM key");
                    false
                }
            }
            Err(_) => {
                self.tpm_key_at_risk.store(true, Ordering::Release);
                Log::warn("TPM health check failed: TPM key can no longer unwrap the data key");
                false
            }
        }
    }

    /// Re-wraps the in-RAM data key directly to a passphrase (used by the TPM-key-at-risk rescue flow).
    pub fn rewrap_to_passphrase(&self, passphrase: &str) -> Result<(), CryptoError> {
        if !Self::valid_new_passphrase(passphrase) {
            return Err(CryptoError::InvalidArgument(
                "A new passphrase must be 8 to 1024 characters.".to_string(),
            ));
        }
        let mut st = self.gate.lock().expect("vault gate");
        let was_tpm = st.file_mode == Some(Self::MODE_TPM);
        {
            let Some(ref key) = st.key else {
                return Err(CryptoError::InvalidState(
                    "Data key not loaded.".to_string(),
                ));
            };
            self.write_wrapped(key, Self::MODE_PASSPHRASE, Some(passphrase))?;
        }
        st.file_mode = Some(Self::MODE_PASSPHRASE);
        st.pass_failures = 0;
        st.pass_locked_until_ms = 0;
        let _ = remove_file_quiet(&self.throttle_file);
        self.tpm_key_at_risk.store(false, Ordering::Release);
        self.dpapi_fallback_notice.store(false, Ordering::Release);
        if was_tpm {
            self.delete_own_tpm_key();
        }
        Log::info("data key re-wrapped with passphrase (rescue)");
        Ok(())
    }

    /// Loads the key without any prompt: unwraps a tpm or dpapi file, or creates a new key when none exists
    /// and the configured mode is not passphrase. Returns `Ok(false)` when a passphrase is needed.
    pub fn try_load_silent(&self) -> Result<bool, CryptoError> {
        let mut st = self.gate.lock().expect("vault gate");
        if st.key.is_some() {
            return Ok(true);
        }
        self.retry_doomed_locked(&mut st)?;
        self.refresh_unreadable_locked(&mut st)?;
        let s = (self.settings)();
        let iso = s.security.memory_isolation;
        match st.file_mode {
            None => {
                if self.data_exists() {
                    return Err(CryptoError::KeyLost("The key file is missing.".to_string()));
                }
                let configured = s.security.key_protection.clone();
                let (mode, fell_back_dpapi) = self.resolve_new_mode_detailed(&configured, true);
                if mode == Self::MODE_PASSPHRASE {
                    return Ok(false);
                }
                let key = SecureKey::random(iso)?;
                self.write_wrapped(&key, mode, None)?;
                self.wrong_account.store(false, Ordering::Release);
                st.tpm_transient_attempts = 0;
                if fell_back_dpapi {
                    self.dpapi_fallback_notice.store(true, Ordering::Release);
                }
                self.set_loaded_locked(&mut st, key, mode);
                Log::info(&format!("data key created, protection {mode}"));
                Ok(true)
            }
            Some(Self::MODE_INVALID) => {
                Err(CryptoError::KeyLost("The key file is damaged.".to_string()))
            }
            Some(Self::MODE_PASSPHRASE) => Ok(false),
            Some(mode) => {
                self.check_owner_sid_mismatch()?;
                let bytes = fs::read(&self.key_file)?;
                let retry_delay = *self
                    .keylost_retry_delay
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let loaded = if mode == Self::MODE_TPM {
                    let tpm = self.tpm_provider();
                    match unwrap_tpm(tpm.as_ref(), &bytes, iso) {
                        Ok(k) => k,
                        Err(UnwrapTpmErr::Transient(hr)) => {
                            return Err(handle_tpm_transient(&mut st, hr));
                        }
                        Err(UnwrapTpmErr::Permanent(_hr)) => {
                            // Fix 7: retry permanent unwrap once before declaring keylost.
                            if !retry_delay.is_zero() {
                                thread::sleep(retry_delay);
                            }
                            match unwrap_tpm(tpm.as_ref(), &bytes, iso) {
                                Ok(k) => k,
                                Err(UnwrapTpmErr::Transient(hr2)) => {
                                    return Err(handle_tpm_transient(&mut st, hr2));
                                }
                                Err(UnwrapTpmErr::Permanent(hr2)) => {
                                    return Err(CryptoError::KeyLost(Self::tpm_key_lost_message(
                                        hr2,
                                    )));
                                }
                                Err(UnwrapTpmErr::Damaged(msg)) => {
                                    return Err(CryptoError::KeyLost(msg));
                                }
                            }
                        }
                        Err(UnwrapTpmErr::Damaged(msg)) => {
                            return Err(CryptoError::KeyLost(msg));
                        }
                    }
                } else {
                    let dpapi = self.dpapi_provider();
                    match unwrap_dpapi(dpapi.as_ref(), &bytes, iso) {
                        Ok(k) => k,
                        Err(CryptoError::KeyLost(_)) => {
                            // Fix 7: retry DPAPI unwrap once before declaring keylost.
                            if !retry_delay.is_zero() {
                                thread::sleep(retry_delay);
                            }
                            unwrap_dpapi(dpapi.as_ref(), &bytes, iso)?
                        }
                        Err(e) => return Err(e),
                    }
                };
                self.wrong_account.store(false, Ordering::Release);
                st.tpm_transient_attempts = 0;
                self.set_loaded_locked(&mut st, loaded, mode);
                self.ensure_owner_sid_written();
                Log::info(&format!("data key loaded, protection {mode}"));
                self.reseal_rsa_file_locked(&st);
                if mode == Self::MODE_TPM
                    && let Some(old_name) = Self::tpm_name_in_file(&bytes)
                    && old_name != self.tpm_key_name
                    && let Some(ref k) = st.key
                {
                    match self.write_wrapped(k, Self::MODE_TPM, None) {
                        Ok(()) => {
                            // The old key is kept: a copied data folder (backup, move that keeps the
                            // original) still needs it, and its name cannot tell a copy from a rename.
                            Log::info("data key re-wrapped under this folder's TPM key");
                        }
                        Err(e) => Log::warn_err(
                            "TPM key rename failed, old wrap kept",
                            &e.to_string(),
                        ),
                    }
                }
                self.migrate_if_needed_locked(&mut st);
                Ok(true)
            }
        }
    }

    pub fn unlock_with_passphrase(&self, passphrase: &str) -> bool {
        if passphrase.is_empty() {
            return false;
        }
        let mut st = self.gate.lock().expect("vault gate");
        if cap_pass_lockout_locked(&mut st) {
            let _ = write_pass_throttle(&self.throttle_file, st.pass_failures, st.pass_locked_until_ms);
        }
        if (st.now)().timestamp_millis() < st.pass_locked_until_ms {
            return false;
        }
        if st.key.is_none()
            && (self.retry_doomed_locked(&mut st).is_err()
                || self.refresh_unreadable_locked(&mut st).is_err())
        {
            return false;
        }
        let s = (self.settings)();
        if st.key.is_some() {
            if st.file_mode == Some(Self::MODE_PASSPHRASE) {
                let Ok(bytes) = fs::read(&self.key_file) else {
                    return false;
                };
                let ok = unwrap_passphrase(&bytes, passphrase, false)
                    .ok()
                    .flatten()
                    .is_some();
                note_passphrase_locked(&mut st, ok, &self.throttle_file);
                if ok {
                    self.ensure_owner_sid_written();
                }
                return ok;
            }
            if s.security.key_protection == Self::MODE_PASSPHRASE {
                if !Self::valid_new_passphrase(passphrase) {
                    return false;
                }
                let was_tpm = st.file_mode == Some(Self::MODE_TPM);
                let res = st
                    .key
                    .as_ref()
                    .ok_or_else(|| CryptoError::InvalidState("No key".to_string()))
                    .and_then(|k| self.write_wrapped(k, Self::MODE_PASSPHRASE, Some(passphrase)));
                if res.is_err() {
                    return false;
                }
                st.file_mode = Some(Self::MODE_PASSPHRASE);
                self.tpm_key_at_risk.store(false, Ordering::Release);
                if was_tpm {
                    self.delete_own_tpm_key();
                }
                Log::info("data key re-wrapped with passphrase");
                return true;
            }
            return false;
        }

        if st.file_mode.is_none() {
            if self.data_exists() || !Self::valid_new_passphrase(passphrase) {
                return false;
            }
            let Ok(key) = SecureKey::random(s.security.memory_isolation) else {
                return false;
            };
            if self
                .write_wrapped(&key, Self::MODE_PASSPHRASE, Some(passphrase))
                .is_err()
            {
                return false;
            }
            self.set_loaded_locked(&mut st, key, Self::MODE_PASSPHRASE);
            Log::info("data key created, protection passphrase");
            return true;
        }

        if st.file_mode != Some(Self::MODE_PASSPHRASE) {
            return false;
        }
        let Ok(bytes) = fs::read(&self.key_file) else {
            return false;
        };
        let unwrapped = unwrap_passphrase(&bytes, passphrase, s.security.memory_isolation)
            .ok()
            .flatten();
        note_passphrase_locked(&mut st, unwrapped.is_some(), &self.throttle_file);
        let Some(key) = unwrapped else {
            Log::info("passphrase unlock failed");
            return false;
        };
        self.set_loaded_locked(&mut st, key, Self::MODE_PASSPHRASE);
        self.ensure_owner_sid_written();
        Log::info("data key unlocked with passphrase");
        self.migrate_if_needed_locked(&mut st);
        true
    }

    /// Re-wraps a loaded key when `security.keyProtection` names `tpm` or `dpapi` and the file uses another mode.
    pub fn migrate_if_needed(&self) {
        let mut st = self.gate.lock().expect("vault gate");
        self.migrate_if_needed_locked(&mut st);
    }

    fn migrate_if_needed_locked(&self, st: &mut VaultState) {
        let Some(ref key) = st.key else {
            return;
        };
        let want_str = (self.settings)().security.key_protection;
        let want: &'static str = match want_str.as_str() {
            Self::MODE_TPM => Self::MODE_TPM,
            Self::MODE_DPAPI => Self::MODE_DPAPI,
            _ => return,
        };
        if st.file_mode == Some(want) {
            return;
        }
        let prev = st.file_mode;
        match self.write_wrapped(key, want, None) {
            Ok(()) => {
                Log::info(&format!(
                    "data key re-wrapped from {} to {want}",
                    prev.unwrap_or("none")
                ));
                if prev == Some(Self::MODE_TPM) {
                    self.delete_own_tpm_key();
                }
                self.tpm_key_at_risk.store(false, Ordering::Release);
                st.file_mode = Some(want);
            }
            Err(e) => {
                Log::warn_err(
                    &format!("re-wrap to {want} failed, {} kept", prev.unwrap_or("none")),
                    &e.to_string(),
                );
            }
        }
    }

    pub fn verify_user(&self, hwnd: isize, reason: &str, cancel: Option<&AtomicBool>) -> bool {
        self.verify_user_detailed(hwnd, reason, cancel).is_verified()
    }

    pub fn verify_user_detailed(
        &self,
        hwnd: isize,
        reason: &str,
        cancel: Option<&AtomicBool>,
    ) -> HelloVerifyResult {
        let msg = if reason.trim().is_empty() {
            "Unlock BetterRecall"
        } else {
            reason
        };
        let res = self.hello_provider().verify(hwnd, msg, cancel);
        if res.is_unavailable() {
            self.hello_available.store(false, Ordering::Release);
            self.hello_checked.store(true, Ordering::Release);
        }
        res
    }

    /// Overwrites and deletes `keys\datakey.bin`, `keys\recovery.bin`, `keys\owner.sid`, and
    /// `keys\passphrase-throttle.bin`, deletes this folder's own TPM key, and zeroes key memory.
    /// The key leaves RAM and the TPM even when the file cannot be shredded (S4-3); the file error is
    /// returned afterwards and the vault refuses to load that file until a later shred succeeds.
    pub fn destroy_key(&self) -> Result<(), CryptoError> {
        let mut st = self.gate.lock().expect("vault gate");
        let file_result = self.shred_key_file();
        let _ = shred_file(&self.recovery_file);
        let _ = remove_file_quiet(&self.owner_file);
        let _ = remove_file_quiet(&self.throttle_file);
        self.delete_own_tpm_key();
        st.key = None;
        st.file_mode = None;
        st.doomed = file_result.is_err();
        st.pass_failures = 0;
        st.pass_locked_until_ms = 0;
        st.tpm_transient_attempts = 0;
        self.tpm_key_at_risk.store(false, Ordering::Release);
        self.dpapi_fallback_notice.store(false, Ordering::Release);
        self.wrong_account.store(false, Ordering::Release);
        st.loaded_gen = st.loaded_gen.wrapping_add(1);
        self.loaded_cv.notify_all();
        match file_result {
            Ok(()) => {
                Log::info("data key destroyed");
                Ok(())
            }
            Err(e) => {
                Log::error_err(
                    "data key removed from memory and TPM, but keys\\datakey.bin could not be deleted (in use)",
                    &e.to_string(),
                );
                Err(CryptoError::Io(e))
            }
        }
    }

    /// Overwrite then delete the key file, retrying for about 2 s while another process holds it.
    fn shred_key_file(&self) -> io::Result<()> {
        shred_file_with_retries(&self.key_file, 20)
    }

    fn shred_key_file_once(&self) -> io::Result<()> {
        shred_file(&self.key_file)
    }

    /// S4-3: a key file that destroy_key could not shred is never loaded; shred it now or fail.
    fn retry_doomed_locked(&self, st: &mut VaultState) -> Result<(), CryptoError> {
        if !st.doomed {
            return Ok(());
        }
        self.shred_key_file_once()?;
        st.doomed = false;
        st.file_mode = None;
        Log::info("old data key file deleted");
        Ok(())
    }

    /// HKDF-SHA256 subkey of the data key. Fails when the key is not loaded.
    pub fn derive(&self, label: &str) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let st = self.gate.lock().expect("vault gate");
        let Some(ref k) = st.key else {
            return Err(CryptoError::InvalidState(
                "Data key not loaded.".to_string(),
            ));
        };
        k.derive(label, 32)
    }

    /// Lengths and parameters of a key file payload fit its mode.
    pub fn payload_valid(file: &[u8], mode: &str) -> bool {
        let p = &file[file.len().min(5)..];
        match mode {
            Self::MODE_TPM if file.get(4) == Some(&Self::SEALED_BYTE) => tpm_seal::blob_valid(p),
            Self::MODE_TPM => {
                if p.len() < 2 {
                    return false;
                }
                let name_len = u16::from_le_bytes([p[0], p[1]]) as usize;
                if name_len == 0 || p.len() < 2 + name_len + 4 {
                    return false;
                }
                let len = i32::from_le_bytes(
                    p[2 + name_len..6 + name_len].try_into().unwrap_or([0; 4]),
                );
                len > 0 && (len as usize) <= p.len() - 6 - name_len
            }
            Self::MODE_DPAPI => {
                if p.len() < 4 {
                    return false;
                }
                let len = i32::from_le_bytes(p[0..4].try_into().unwrap_or([0; 4]));
                len > 0 && (len as usize) <= p.len() - 4
            }
            Self::MODE_PASSPHRASE => {
                if p.len() < Self::PASSPHRASE_PAYLOAD {
                    return false;
                }
                let mem = i32::from_le_bytes(p[0..4].try_into().unwrap_or([0; 4]));
                let passes = i32::from_le_bytes(p[4..8].try_into().unwrap_or([0; 4]));
                let lanes = i32::from_le_bytes(p[8..12].try_into().unwrap_or([0; 4]));
                (8192..=4 * 1024 * 1024).contains(&mem)
                    && (1..=64).contains(&passes)
                    && (1..=64).contains(&lanes)
            }
            _ => false,
        }
    }

    /// Argon2id KDF (RFC 9106 v1.3, 32-byte output).
    pub fn argon(
        passphrase: &str,
        salt: &[u8],
        mem_kib: i32,
        passes: i32,
        lanes: i32,
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let params = Params::new(mem_kib as u32, passes as u32, lanes as u32, Some(32))
            .map_err(|e| CryptoError::Cryptographic(format!("Argon2 params invalid: {e}")))?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut out = Zeroizing::new(vec![0u8; 32]);
        argon2
            .hash_password_into(passphrase.as_bytes(), salt, &mut out)
            .map_err(|e| CryptoError::Cryptographic(format!("Argon2id failed: {e}")))?;
        Ok(out)
    }

    /// C5: re-reads a key file that could not be read before. A read failure now is an
    /// `Io` error (store open retries as `storeerror`), never `KeyLost`.
    fn refresh_unreadable_locked(&self, st: &mut VaultState) -> Result<(), CryptoError> {
        if st.file_mode != Some(Self::MODE_UNREADABLE) {
            return Ok(());
        }
        match read_file_mode(&self.key_file) {
            Err(ModeReadError::Io(e)) => Err(CryptoError::Io(e)),
            r => {
                st.file_mode = mode_from_read(r);
                Ok(())
            }
        }
    }

    fn set_loaded_locked(&self, st: &mut VaultState, key: SecureKey, mode: &'static str) {
        st.key = Some(key);
        st.file_mode = Some(mode);
        st.loaded_gen = st.loaded_gen.wrapping_add(1);
        self.loaded_cv.notify_all();
    }

    fn check_owner_sid_mismatch(&self) -> Result<(), CryptoError> {
        let Ok(raw) = fs::read_to_string(&self.owner_file) else {
            return Ok(());
        };
        let stored = raw.trim();
        if stored.is_empty() {
            return Ok(());
        }
        if let Some(cur) = self.current_sid()
            && !stored.eq_ignore_ascii_case(&cur)
        {
            self.wrong_account.store(true, Ordering::Release);
            return Err(CryptoError::KeyLost(Self::ERR_WRONG_ACCOUNT.to_string()));
        }
        Ok(())
    }

    fn write_owner_sid(&self) {
        let Some(sid) = self.current_sid() else {
            return;
        };
        if sid.trim().is_empty() {
            return;
        }
        if let Some(parent) = self.owner_file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut tmp_os = self.owner_file.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp = PathBuf::from(tmp_os);
        let written = (|| -> io::Result<()> {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .share_mode(0)
                .open(&tmp)?;
            f.write_all(sid.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if written.is_ok() {
            let _ = win32::move_replace(&tmp, &self.owner_file);
        }
    }

    fn ensure_owner_sid_written(&self) {
        if !self.owner_file.exists() {
            self.write_owner_sid();
        }
    }

    fn data_exists(&self) -> bool {
        if DataPaths::store_db(&self.home).exists() {
            return true;
        }
        let kf = DataPaths::keyframes_dir(&self.home);
        if !kf.exists() {
            return false;
        }
        match fs::read_dir(&kf) {
            Ok(entries) => entries.filter_map(|e| e.ok()).any(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case("db"))
            }),
            Err(_) => true,
        }
    }

    fn delete_own_tpm_key(&self) {
        let Some(name) = Self::owned_tpm_key(&self.tpm_key_name) else {
            return;
        };
        let tpm = self.tpm_provider();
        if let Err(hr) = tpm.delete_key(name) {
            Log::debug(&format!("TPM key delete skipped: 0x{:08X}", hr as u32));
        }
    }

    fn resolve_new_mode(&self, configured: &str, probe: bool) -> &'static str {
        self.resolve_new_mode_detailed(configured, probe).0
    }

    /// Returns `(chosen_mode, fell_back_from_auto_to_dpapi)`.
    fn resolve_new_mode_detailed(&self, configured: &str, probe: bool) -> (&'static str, bool) {
        match configured {
            Self::MODE_TPM => return (Self::MODE_TPM, false),
            Self::MODE_PASSPHRASE => return (Self::MODE_PASSPHRASE, false),
            Self::MODE_DPAPI => return (Self::MODE_DPAPI, false),
            _ => {}
        }
        let tpm = self.tpm_provider();
        if tpm.seal_available() {
            return (Self::MODE_TPM, false);
        }
        if !probe {
            return if tpm.provider_available() {
                (Self::MODE_TPM, false)
            } else {
                (Self::MODE_DPAPI, false)
            };
        }
        match tpm.ensure_key(&self.tpm_key_name) {
            Ok(()) => (Self::MODE_TPM, false),
            Err(hr) => {
                Log::info(&format!(
                    "TPM not usable (0x{:08X}), dpapi chosen",
                    hr as u32
                ));
                (Self::MODE_DPAPI, true)
            }
        }
    }

    fn write_wrapped(
        &self,
        key: &SecureKey,
        mode: &str,
        passphrase: Option<&str>,
    ) -> Result<(), CryptoError> {
        let (mem_kib, passes, lanes) = self.argon_params();
        let mut mode_byte = match mode {
            Self::MODE_TPM => 1,
            Self::MODE_PASSPHRASE => 2,
            _ => 3,
        };
        let payload = match mode {
            Self::MODE_TPM => {
                let (byte, payload) = self.wrap_tpm(key)?;
                mode_byte = byte;
                payload
            }
            Self::MODE_DPAPI => {
                let dpapi = self.dpapi_provider();
                key.use_key(|k| dpapi_wrap(dpapi.as_ref(), k))??
            }
            Self::MODE_PASSPHRASE => {
                let pw = passphrase.ok_or_else(|| {
                    CryptoError::InvalidArgument("Passphrase required.".to_string())
                })?;
                wrap_passphrase(key, pw, mem_kib, passes, lanes)?
            }
            _ => return Err(CryptoError::InvalidArgument("Unknown mode.".to_string())),
        };
        let mut file = Vec::with_capacity(5 + payload.len());
        file.extend_from_slice(&Self::MAGIC);
        file.push(mode_byte);
        file.extend_from_slice(&payload);

        if let Some(parent) = self.key_file.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut tmp_os = self.key_file.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp = PathBuf::from(tmp_os);
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .share_mode(0)
                .open(&tmp)?;
            f.write_all(&file)?;
            f.sync_all()?;
        }
        win32::move_durable(&tmp, &self.key_file)?;
        self.write_owner_sid();
        Ok(())
    }

    /// Returns `(mode byte, payload)`: a verified TPM sealed blob (byte 4) when the TPM can
    /// seal, else the RSA PCP wrap (byte 1) as before 0.4.5.
    fn wrap_tpm(&self, key: &SecureKey) -> Result<(u8, Vec<u8>), CryptoError> {
        let tpm = self.tpm_provider();
        if tpm.seal_available() {
            match key.use_key(|k| seal_verified(tpm.as_ref(), k))? {
                Ok(blob) => return Ok((Self::SEALED_BYTE, blob)),
                Err(hr) => Log::warn(&format!(
                    "TPM seal failed (0x{:08X}), RSA key wrap used",
                    hr as u32
                )),
            }
        }
        let wrapped = key
            .use_key(|k| tpm.encrypt(&self.tpm_key_name, k))?
            .map_err(|hr| {
                CryptoError::Cryptographic(format!("TPM encrypt failed: 0x{:08X}", hr as u32))
            })?;
        let name = self.tpm_key_name.as_bytes();
        let mut payload = Vec::with_capacity(2 + name.len() + 4 + wrapped.len());
        payload.extend_from_slice(&(name.len() as u16).to_le_bytes());
        payload.extend_from_slice(name);
        payload.extend_from_slice(&(wrapped.len() as i32).to_le_bytes());
        payload.extend_from_slice(&wrapped);
        Ok((1, payload))
    }

    /// 0.4.5: a loaded RSA-wrapped (mode byte 1) key file is resealed in the TPM, and the RSA
    /// key is deleted only after the new file is in place. Any failure keeps the old file.
    fn reseal_rsa_file_locked(&self, st: &VaultState) {
        if st.file_mode != Some(Self::MODE_TPM) {
            return;
        }
        let Some(ref key) = st.key else {
            return;
        };
        let Ok(bytes) = fs::read(&self.key_file) else {
            return;
        };
        if bytes.get(4) != Some(&1) || !self.tpm_provider().seal_available() {
            return;
        }
        match self.write_wrapped(key, Self::MODE_TPM, None) {
            Ok(()) => {
                let sealed = fs::read(&self.key_file)
                    .map(|b| b.get(4) == Some(&Self::SEALED_BYTE))
                    .unwrap_or(false);
                if sealed {
                    self.delete_own_tpm_key();
                    Log::info("data key resealed in the TPM (RSA key wrap removed)");
                }
            }
            Err(e) => Log::warn(&format!("TPM reseal failed, RSA key wrap kept: {e}")),
        }
    }
}

/// Seals `k` and unseals the blob again before it is used: a blob is only written when the
/// TPM has shown it gives the same key back.
fn seal_verified(tpm: &dyn TpmProvider, k: &[u8]) -> Result<Vec<u8>, i32> {
    let blob = tpm.seal(k)?;
    let back = Zeroizing::new(tpm.unseal(&blob)?);
    if back.as_slice() != k {
        return Err(tpm_seal::E_UNEXPECTED);
    }
    Ok(blob)
}

fn handle_tpm_transient(st: &mut VaultState, hr: i32) -> CryptoError {
    st.tpm_transient_attempts = st.tpm_transient_attempts.saturating_add(1);
    if st.tpm_transient_attempts >= KeyVault::TPM_TRANSIENT_MAX_RETRIES {
        CryptoError::KeyLost(KeyVault::tpm_key_lost_message(hr))
    } else {
        CryptoError::Cryptographic(format!("TPM transient error: 0x{:08X}", hr as u32))
    }
}

fn cap_pass_lockout_locked(st: &mut VaultState) -> bool {
    if st.pass_locked_until_ms == 0 {
        return false;
    }
    let cap = ((st.now)() + ChronoDuration::seconds(UnlockPassword::MAX_WAIT_SECONDS as i64))
        .timestamp_millis();
    if st.pass_locked_until_ms > cap {
        st.pass_locked_until_ms = cap;
        return true;
    }
    false
}

fn note_passphrase_locked(st: &mut VaultState, ok: bool, throttle_file: &Path) {
    if ok {
        let had = st.pass_failures != 0 || st.pass_locked_until_ms != 0;
        st.pass_failures = 0;
        st.pass_locked_until_ms = 0;
        if had {
            let _ = remove_file_quiet(throttle_file);
        }
        return;
    }
    st.pass_failures += 1;
    if st.pass_failures >= UnlockPassword::FREE_TRIES {
        let extra = (st.pass_failures - UnlockPassword::FREE_TRIES).min(5) as u32;
        let seconds = (30i64 * (1i64 << extra)).min(900);
        st.pass_locked_until_ms = ((st.now)() + ChronoDuration::seconds(seconds)).timestamp_millis();
        Log::info(&format!(
            "passphrase wrong ({} in a row), tries paused",
            st.pass_failures
        ));
    }
    let _ = write_pass_throttle(throttle_file, st.pass_failures, st.pass_locked_until_ms);
}

fn read_pass_throttle(path: &Path) -> Option<(i32, i64)> {
    let b = fs::read(path).ok()?;
    if b.len() != KeyVault::THROTTLE_FILE_LEN || b[..4] != KeyVault::THROTTLE_MAGIC {
        return None;
    }
    let failures = i32::from_le_bytes(b[4..8].try_into().ok()?);
    let locked_until_ms = i64::from_le_bytes(b[8..16].try_into().ok()?);
    if failures < 0 {
        return None;
    }
    Some((failures, locked_until_ms))
}

fn write_pass_throttle(path: &Path, failures: i32, locked_until_ms: i64) -> io::Result<()> {
    let mut b = [0u8; KeyVault::THROTTLE_FILE_LEN];
    b[..4].copy_from_slice(&KeyVault::THROTTLE_MAGIC);
    b[4..8].copy_from_slice(&failures.to_le_bytes());
    b[8..16].copy_from_slice(&locked_until_ms.to_le_bytes());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(&tmp)?;
        f.write_all(&b)?;
        f.sync_all()?;
    }
    win32::move_replace(&tmp, path)
}

fn read_recovery_record(path: &Path) -> Option<RecoveryRecord> {
    let b = fs::read(path).ok()?;
    if b.len() != KeyVault::RECOVERY_FILE_LEN || b[..4] != KeyVault::RECOVERY_MAGIC {
        return None;
    }
    let p = &b[4..];
    let mem_kib = i32::from_le_bytes(p[0..4].try_into().ok()?);
    let passes = i32::from_le_bytes(p[4..8].try_into().ok()?);
    let lanes = i32::from_le_bytes(p[8..12].try_into().ok()?);
    if !(8..=4 * 1024 * 1024).contains(&mem_kib)
        || !(1..=64).contains(&passes)
        || !(1..=64).contains(&lanes)
    {
        return None;
    }
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&p[12..28]);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&p[28..40]);
    let mut ct = [0u8; 32];
    ct.copy_from_slice(&p[40..72]);
    let mut tag = [0u8; 16];
    tag.copy_from_slice(&p[72..88]);
    let failures = i32::from_le_bytes(p[88..92].try_into().ok()?);
    let locked_until_ms = i64::from_le_bytes(p[92..100].try_into().ok()?);
    Some(RecoveryRecord {
        mem_kib,
        passes,
        lanes,
        salt,
        nonce,
        ct,
        tag,
        failures: failures.max(0),
        locked_until_ms,
    })
}

fn write_recovery_record(path: &Path, r: &RecoveryRecord) -> io::Result<()> {
    let mut b = [0u8; KeyVault::RECOVERY_FILE_LEN];
    b[..4].copy_from_slice(&KeyVault::RECOVERY_MAGIC);
    b[4..8].copy_from_slice(&r.mem_kib.to_le_bytes());
    b[8..12].copy_from_slice(&r.passes.to_le_bytes());
    b[12..16].copy_from_slice(&r.lanes.to_le_bytes());
    b[16..32].copy_from_slice(&r.salt);
    b[32..44].copy_from_slice(&r.nonce);
    b[44..76].copy_from_slice(&r.ct);
    b[76..92].copy_from_slice(&r.tag);
    b[92..96].copy_from_slice(&r.failures.to_le_bytes());
    b[96..104].copy_from_slice(&r.locked_until_ms.to_le_bytes());

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(&tmp)?;
        f.write_all(&b)?;
        f.sync_all()?;
    }
    win32::move_durable(&tmp, path)
}

fn unwrap_recovery_record(
    r: &RecoveryRecord,
    normalized_code: &str,
    iso: bool,
) -> Result<Option<SecureKey>, CryptoError> {
    let kek = KeyVault::argon(normalized_code, &r.salt, r.mem_kib, r.passes, r.lanes)?;
    let gcm = Aes256Gcm::new_from_slice(&kek)
        .map_err(|_| CryptoError::Cryptographic("Invalid KEK.".to_string()))?;
    let mut plain = Zeroizing::new(r.ct.to_vec());
    if gcm
        .decrypt_in_place_detached(
            Nonce::from_slice(&r.nonce),
            b"BRR1-recovery",
            &mut plain,
            Tag::from_slice(&r.tag),
        )
        .is_err()
    {
        return Ok(None);
    }
    Ok(Some(SecureKey::new(&plain, iso)?))
}

fn remove_file_quiet(path: &Path) -> io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    fs::remove_file(path)
}

fn shred_file_with_retries(path: &Path, attempts: u32) -> io::Result<()> {
    let mut last = Ok(());
    for attempt in 0..attempts {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(100));
        }
        last = shred_file(path);
        if last.is_ok() {
            return last;
        }
    }
    last
}

fn shred_file(path: &Path) -> io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let len = fs::metadata(path)?.len() as usize;
    let mut junk = vec![0u8; len.max(64)];
    win32::fill_random(&mut junk);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(path)?;
        f.write_all(&junk)?;
        f.sync_all()?;
    }
    fs::remove_file(path)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

enum ModeReadError {
    /// The file could not be read now; may succeed later.
    Io(io::Error),
    /// The file was read and its contents are not a valid key file.
    Damaged(&'static str),
}

fn read_file_mode(key_file: &Path) -> Result<Option<&'static str>, ModeReadError> {
    let file = match fs::read(key_file) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ModeReadError::Io(e)),
    };
    if file.len() < 5 || file[..4] != KeyVault::MAGIC {
        return Err(ModeReadError::Damaged("Bad key file."));
    }
    let mode = match file[4] {
        1 | KeyVault::SEALED_BYTE => KeyVault::MODE_TPM,
        2 => KeyVault::MODE_PASSPHRASE,
        3 => KeyVault::MODE_DPAPI,
        _ => return Err(ModeReadError::Damaged("Bad key file mode.")),
    };
    if !KeyVault::payload_valid(&file, mode) {
        return Err(ModeReadError::Damaged("Truncated or damaged key file."));
    }
    Ok(Some(mode))
}

/// C5: only a file that was read and is bad counts as damaged; a read failure is retried later.
fn mode_from_read(r: Result<Option<&'static str>, ModeReadError>) -> Option<&'static str> {
    match r {
        Ok(m) => m,
        Err(ModeReadError::Damaged(why)) => {
            Log::error_err("key file damaged", why);
            Some(KeyVault::MODE_INVALID)
        }
        Err(ModeReadError::Io(e)) => {
            Log::warn_err("key file unreadable, will retry", &format!("{:?}", e.kind()));
            Some(KeyVault::MODE_UNREADABLE)
        }
    }
}

fn require_valid(file: &[u8], mode: &str) -> Result<(), CryptoError> {
    if !KeyVault::payload_valid(file, mode) {
        return Err(CryptoError::KeyLost("The key file is damaged.".to_string()));
    }
    Ok(())
}

fn checked_32(mut plain: Vec<u8>, iso: bool) -> Result<SecureKey, CryptoError> {
    let res = if plain.len() != 32 {
        Err(CryptoError::KeyLost("The key file is damaged.".to_string()))
    } else {
        SecureKey::new(&plain, iso)
    };
    plain.zeroize();
    res
}

fn dpapi_wrap(dpapi: &dyn DpapiProvider, data: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let blob = dpapi
        .protect(data, "BetterRecall data key")
        .map_err(|code| CryptoError::Cryptographic(format!("CryptProtectData failed: {code}")))?;
    let mut payload = Vec::with_capacity(4 + blob.len());
    payload.extend_from_slice(&(blob.len() as i32).to_le_bytes());
    payload.extend_from_slice(&blob);
    Ok(payload)
}

fn unwrap_dpapi(
    dpapi: &dyn DpapiProvider,
    file: &[u8],
    iso: bool,
) -> Result<SecureKey, CryptoError> {
    require_valid(file, KeyVault::MODE_DPAPI)?;
    let p = &file[5..];
    let len = i32::from_le_bytes(p[0..4].try_into().unwrap()) as usize;
    let plain = dpapi.unprotect(&p[4..4 + len]).map_err(|_| {
        CryptoError::KeyLost(
            "DPAPI cannot decrypt the data key (another Windows account, or its keys were reset)."
                .to_string(),
        )
    })?;
    checked_32(plain, iso)
}

fn unwrap_tpm(
    tpm: &dyn TpmProvider,
    file: &[u8],
    iso: bool,
) -> Result<SecureKey, UnwrapTpmErr> {
    if !KeyVault::payload_valid(file, KeyVault::MODE_TPM) {
        return Err(UnwrapTpmErr::Damaged("The key file is damaged.".to_string()));
    }
    if file[4] == KeyVault::SEALED_BYTE {
        let plain = tpm.unseal(&file[5..]).map_err(|hr| {
            if win32::tpm_transient(hr) {
                UnwrapTpmErr::Transient(hr)
            } else {
                UnwrapTpmErr::Permanent(hr)
            }
        })?;
        return checked_32(plain, iso).map_err(|e| UnwrapTpmErr::Damaged(e.to_string()));
    }
    let p = &file[5..];
    let name_len = u16::from_le_bytes([p[0], p[1]]) as usize;
    let Ok(name) = std::str::from_utf8(&p[2..2 + name_len]) else {
        return Err(UnwrapTpmErr::Damaged("The key file is damaged.".to_string()));
    };
    let len = i32::from_le_bytes(p[2 + name_len..6 + name_len].try_into().unwrap()) as usize;
    let wrapped = &p[6 + name_len..6 + name_len + len];
    let plain = match tpm.decrypt(name, wrapped) {
        Ok(v) => v,
        Err(hr) if hr == win32::NTE_BAD_KEYSET => {
            return Err(UnwrapTpmErr::Permanent(hr));
        }
        Err(hr) if win32::tpm_transient(hr) => {
            return Err(UnwrapTpmErr::Transient(hr));
        }
        Err(hr) => {
            return Err(UnwrapTpmErr::Permanent(hr));
        }
    };
    checked_32(plain, iso).map_err(|e| UnwrapTpmErr::Damaged(e.to_string()))
}

fn wrap_passphrase(
    key: &SecureKey,
    passphrase: &str,
    mem_kib: i32,
    passes: i32,
    lanes: i32,
) -> Result<Vec<u8>, CryptoError> {
    let mut salt = [0u8; 16];
    win32::fill_random(&mut salt);
    let kek = KeyVault::argon(passphrase, &salt, mem_kib, passes, lanes)?;
    let mut nonce = [0u8; 12];
    win32::fill_random(&mut nonce);
    let gcm = Aes256Gcm::new_from_slice(&kek)
        .map_err(|_| CryptoError::Cryptographic("Invalid KEK.".to_string()))?;

    let (ct, tag) = key.use_key(|k| {
        let mut buf = k.to_vec();
        let tag = gcm
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), b"BRK1-pass", &mut buf)
            .map_err(|_| CryptoError::Cryptographic("Passphrase wrap failed.".to_string()))?;
        Ok::<_, CryptoError>((buf, tag))
    })??;

    let mut payload = Vec::with_capacity(KeyVault::PASSPHRASE_PAYLOAD);
    payload.extend_from_slice(&mem_kib.to_le_bytes());
    payload.extend_from_slice(&passes.to_le_bytes());
    payload.extend_from_slice(&lanes.to_le_bytes());
    payload.extend_from_slice(&salt);
    payload.extend_from_slice(&nonce);
    payload.extend_from_slice(&ct);
    payload.extend_from_slice(tag.as_slice());
    Ok(payload)
}

fn unwrap_passphrase(
    file: &[u8],
    passphrase: &str,
    iso: bool,
) -> Result<Option<SecureKey>, CryptoError> {
    require_valid(file, KeyVault::MODE_PASSPHRASE)?;
    let p = &file[5..];
    let mem = i32::from_le_bytes(p[0..4].try_into().unwrap());
    let passes = i32::from_le_bytes(p[4..8].try_into().unwrap());
    let lanes = i32::from_le_bytes(p[8..12].try_into().unwrap());
    let salt = &p[12..28];
    let nonce = &p[28..40];
    let ct = &p[40..72];
    let tag = &p[72..88];

    let kek = KeyVault::argon(passphrase, salt, mem, passes, lanes)?;
    let gcm = Aes256Gcm::new_from_slice(&kek)
        .map_err(|_| CryptoError::Cryptographic("Invalid KEK.".to_string()))?;
    let mut plain = Zeroizing::new(ct.to_vec());
    if gcm
        .decrypt_in_place_detached(
            Nonce::from_slice(nonce),
            b"BRK1-pass",
            &mut plain,
            Tag::from_slice(tag),
        )
        .is_err()
    {
        return Ok(None);
    }
    Ok(Some(SecureKey::new(&plain, iso)?))
}
