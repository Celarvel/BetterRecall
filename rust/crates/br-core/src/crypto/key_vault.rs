// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use aes_gcm::aead::AeadInPlace;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, Tag};
use argon2::{Algorithm, Argon2, Params, Version};
use br_contracts::atomic_file::with_suffix;
use br_contracts::{DataPaths, PipeNames, Settings};
use chrono::{DateTime, Utc};
use zeroize::{Zeroize, Zeroizing};

use crate::atomic_file;
use crate::crypto::unlock_password::{ClockFn, steady_clock};
use crate::crypto::{
    CryptoError, HelloInterop, HelloVerifyResult, SecureKey, UnlockPassword, tpm_seal,
};
use crate::log::Log;
use crate::settings_guard::ct_eq;
use crate::store::set_aside::key_fits;
use crate::win32;

const ARGON_MOST_KIB: i32 = 1 << 20;
pub(crate) const STORE_LABEL: &str = "betterrecall-sqlite";

type SettingsFn = Arc<dyn Fn() -> Settings + Send + Sync>;
type SidFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

pub trait TpmProvider: Send + Sync {
    fn provider_available(&self) -> bool;
    fn ensure_key(&self, name: &str) -> Result<(), i32>;
    fn encrypt(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>, i32>;
    fn decrypt(&self, name: &str, wrapped: &[u8]) -> Result<Vec<u8>, i32>;
    fn delete_key(&self, name: &str) -> Result<(), i32>;
    fn seal_available(&self) -> bool {
        false
    }
    fn seal(&self, _plain: &[u8]) -> Result<Vec<u8>, i32> {
        Err(win32::NTE_BAD_KEYSET)
    }
    fn unseal(&self, _blob: &[u8]) -> Result<Vec<u8>, i32> {
        Err(win32::NTE_BAD_KEYSET)
    }
}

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

pub trait DpapiProvider: Send + Sync {
    fn protect(&self, data: &[u8], description: &str) -> Result<Vec<u8>, u32>;
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, u32>;
}

pub struct Win32DpapiProvider;

impl DpapiProvider for Win32DpapiProvider {
    fn protect(&self, data: &[u8], description: &str) -> Result<Vec<u8>, u32> {
        win32::dpapi_protect(data, description)
    }
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, u32> {
        win32::dpapi_unprotect(blob)
    }
}

pub trait HelloProvider: Send + Sync {
    fn check_availability(&self) -> HelloVerifyResult;
    fn verify(&self, hwnd: isize, message: &str, cancel: Option<&AtomicBool>) -> HelloVerifyResult;
}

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
    tpm_key_lost: AtomicBool,
    key_file_unkept: AtomicBool,
    own_file: Mutex<Vec<u8>>,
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
    const MODE_UNREADABLE: &'static str = "unreadable";
    pub const MODE_TPM: &'static str = "tpm";
    pub const MODE_PASSPHRASE: &'static str = "passphrase";
    pub const MODE_DPAPI: &'static str = "dpapi";

    pub const TPM_PROVIDER: &'static str = "Microsoft Platform Crypto Provider";
    pub const LEGACY_TPM_KEY_NAME: &'static str = br_contracts::LEGACY_TPM_KEY_NAME;
    pub const TPM_TRANSIENT_MAX_RETRIES: u32 = 5;
    pub const ERR_WRONG_ACCOUNT: &'static str =
        "This BetterRecall data belongs to another Windows account.";

    const MAGIC: [u8; 4] = *b"BRK1";
    const SEALED_BYTE: u8 = 4;
    const KEPT_KEY_PREFIX: &'static str = "datakey.bin.kept-";
    const KEPT_AHEAD: Duration = Duration::from_secs(20 * 365 * 24 * 3600);
    const RECOVERY_MAGIC: [u8; 4] = *b"BRR1";
    const RECOVERY_FILE_LEN: usize = 4 + 12 + 16 + 12 + 32 + 16 + 4 + 8;
    const THROTTLE_MAGIC: [u8; 4] = *b"BRT1";
    const THROTTLE_FILE_LEN: usize = 4 + 4 + 8;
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
            with_kept_count(&throttle_file, kept_tries(&throttle_file));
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
                .spawn(move || probe_with_logon_retry(hp.as_ref(), hello_retry_delay, &avail, &checked));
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
                now: steady_clock(Utc::now, win32::tick_count64),
            }),
            loaded_cv: Condvar::new(),
            hello_available,
            hello_checked,
            tpm_key_at_risk: AtomicBool::new(false),
            tpm_key_lost: AtomicBool::new(false),
            key_file_unkept: AtomicBool::new(false),
            own_file: Mutex::new(Vec::new()),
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

    pub fn tpm_key_lost_message(hr: i32) -> String {
        format!(
            "The TPM no longer has the key that protects your data (code 0x{:08X}).",
            hr as u32
        )
    }

    pub fn set_now_for_test(&self, now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) {
        self.gate.lock().expect("vault gate").now = Arc::new(now);
    }

    pub fn set_hello_available_for_test(&self, available: bool) {
        *self.hello.lock().unwrap_or_else(|e| e.into_inner()) =
            Arc::new(FixedHelloProvider::new(available));
        self.hello_available.store(available, Ordering::Release);
        self.hello_checked.store(true, Ordering::Release);
    }

    pub fn set_tpm_provider_for_test(&self, provider: Arc<dyn TpmProvider>) {
        *self.tpm.lock().unwrap_or_else(|e| e.into_inner()) = provider;
    }

    pub fn set_dpapi_provider_for_test(&self, provider: Arc<dyn DpapiProvider>) {
        *self.dpapi.lock().unwrap_or_else(|e| e.into_inner()) = provider;
    }

    pub fn set_hello_provider_for_test(&self, provider: Arc<dyn HelloProvider>) {
        *self.hello.lock().unwrap_or_else(|e| e.into_inner()) = provider;
    }

    pub fn set_sid_provider_for_test(
        &self,
        sid: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) {
        *self.sid_fn.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(sid);
    }

    pub fn set_keylost_retry_delay_for_test(&self, delay: Duration) {
        *self
            .keylost_retry_delay
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = delay;
    }

    pub fn set_hello_retry_delay_for_test(&self, delay: Duration) {
        *self
            .hello_retry_delay
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = delay;
    }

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

    pub fn set_hello_unavailable(&self) {
        self.hello_available.store(false, Ordering::Release);
        self.hello_checked.store(true, Ordering::Release);
    }

    pub fn reprobe_hello_detailed(&self) -> HelloVerifyResult {
        let res = self.hello_provider().check_availability();
        self.hello_available
            .store(res.is_verified(), Ordering::Release);
        self.hello_checked.store(true, Ordering::Release);
        res
    }

    pub fn reprobe_hello(&self) -> bool {
        self.reprobe_hello_detailed().is_verified()
    }

    pub fn probe_hello_with_logon_retry(&self) -> bool {
        let delay = *self
            .hello_retry_delay
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        probe_with_logon_retry(
            self.hello_provider().as_ref(),
            delay,
            &self.hello_available,
            &self.hello_checked,
        )
    }

    pub fn tpm_key_at_risk(&self) -> bool {
        self.tpm_key_at_risk.load(Ordering::Acquire)
    }

    // PRIVACY: true only when the TPM refused the very file this process wrote or loaded; a missing, blocked or changed file does not count, because anyone at the PC can cause that.
    pub fn tpm_key_lost(&self) -> bool {
        self.tpm_key_at_risk() && self.tpm_key_lost.load(Ordering::Acquire)
    }

    fn is_own_file(&self, bytes: &[u8]) -> bool {
        *self.own_file.lock().unwrap_or_else(|e| e.into_inner()) == bytes
    }

    fn note_own_file(&self, bytes: Vec<u8>) {
        *self.own_file.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
    }

    pub fn dpapi_fallback_notice(&self) -> bool {
        self.dpapi_fallback_notice.load(Ordering::Acquire)
    }

    pub fn dismiss_dpapi_fallback_notice(&self) {
        self.dpapi_fallback_notice.store(false, Ordering::Release);
    }

    pub fn wrong_account(&self) -> bool {
        self.wrong_account.load(Ordering::Acquire)
    }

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

    pub fn needs_passphrase(&self) -> bool {
        let mut st = self.gate.lock().expect("vault gate");
        if st.key.is_some() {
            return false;
        }
        if self.refresh_unreadable_locked(&mut st).is_err() && st.file_mode.is_some() {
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

    pub fn passphrase_retry_after_seconds(&self) -> i32 {
        let mut st = self.gate.lock().expect("vault gate");
        let now = (st.now)();
        if UnlockPassword::cap_lockout(&mut st.pass_locked_until_ms, now) {
            let _ = write_pass_throttle(&self.throttle_file, st.pass_failures, st.pass_locked_until_ms);
        }
        UnlockPassword::wait_seconds(st.pass_locked_until_ms, now)
    }

    pub fn would_set_passphrase(&self) -> bool {
        let st = self.gate.lock().expect("vault gate");
        if st.key.is_some() {
            st.file_mode != Some(Self::MODE_PASSPHRASE)
                && (self.settings)().security.key_protection == Self::MODE_PASSPHRASE
        } else {
            self.would_create_key(&st)
        }
    }

    // PRIVACY: true only when it is sure that there is no key file and no data; a file that cannot be asked about counts as there, and so does everything when the data folder is missing.
    fn would_create_key(&self, st: &VaultState) -> bool {
        let missing = |p: &Path| matches!(p.try_exists(), Ok(false));
        st.file_mode.is_none()
            && self.home.is_dir()
            && (st.doomed || missing(&self.key_file))
            && missing(&DataPaths::store_db(&self.home))
            && DataPaths::keyframes_dir(&self.home).try_exists().is_ok()
            && !self.data_exists()
    }

    pub fn valid_new_passphrase(p: &str) -> bool {
        let len = p.encode_utf16().count();
        (Self::PASSPHRASE_MIN_LENGTH..=Self::PASSPHRASE_MAX_LENGTH).contains(&len)
            && !p.trim().is_empty()
    }

    pub fn tpm_key_name_for(home: &Path) -> String {
        br_contracts::tpm_key_name_for(home)
    }

    pub fn owned_tpm_key(own_name: &str) -> Option<&str> {
        if own_name == Self::LEGACY_TPM_KEY_NAME {
            None
        } else {
            Some(own_name)
        }
    }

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

    pub fn normalize_recovery_code(input: &str) -> String {
        input
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect()
    }

    pub fn has_recovery_code(&self) -> Result<bool, CryptoError> {
        let st = self.gate.lock().expect("vault gate");
        Ok(self.recovery_record(&st)?.is_some())
    }

    // PRIVACY: a recovery file that is still to be deleted belongs to a deleted key and opens nothing.
    fn recovery_record(&self, st: &VaultState) -> io::Result<Option<RecoveryRecord>> {
        if st.doomed {
            return Ok(None);
        }
        read_recovery_record(&self.recovery_file)
    }

    pub fn recovery_retry_after_seconds(&self) -> i32 {
        let st = self.gate.lock().expect("vault gate");
        let Ok(Some(mut rec)) = self.recovery_record(&st) else {
            return 0;
        };
        (rec.failures, rec.locked_until_ms) =
            with_kept_count(&self.recovery_file, (rec.failures, rec.locked_until_ms));
        let now = (st.now)();
        if UnlockPassword::cap_lockout(&mut rec.locked_until_ms, now) {
            let _ = write_recovery_record(&self.recovery_file, &rec);
        }
        UnlockPassword::wait_seconds(rec.locked_until_ms, now)
    }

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
        keep_count(&self.recovery_file, None);
        Log::info("recovery code created");
        Ok(code)
    }

    pub fn remove_recovery_code(&self) -> Result<(), CryptoError> {
        let _st = self.gate.lock().expect("vault gate");
        shred_file(&self.recovery_file)?;
        keep_count(&self.recovery_file, None);
        Log::info("recovery code removed");
        Ok(())
    }

    pub fn check_recovery_code(&self, code: &str) -> Result<bool, CryptoError> {
        let st = self.gate.lock().expect("vault gate");
        let Some(key) = self.recovery_unwrap_counted(&st, code)? else {
            return Ok(false);
        };
        self.proves_key_of_the_data(&st, &key)?;
        Ok(true)
    }

    // PRIVACY: the code of an earlier data key must not replace the key of the data that is here now, or that data is lost at the next start. Ok(false) means that no data is left to tell.
    fn proves_key_of_the_data(&self, st: &VaultState, key: &SecureKey) -> Result<bool, CryptoError> {
        let label = key.derive(STORE_LABEL, 32)?;
        if let Some(loaded) = &st.key
            && loaded.derive(STORE_LABEL, 32)? == label
        {
            return Ok(true);
        }
        match key_fits(&DataPaths::store_db(&self.home), &label)? {
            Some(true) => Ok(true),
            None if st.key.is_none() => Ok(false),
            _ => {
                Log::warn("recovery code refused: it belongs to an earlier data key, not to the data here");
                Err(CryptoError::EarlierKey)
            }
        }
    }

    fn kept_key_files(&self) -> Vec<PathBuf> {
        let Some(entries) = self.key_file.parent().and_then(|d| fs::read_dir(d).ok()) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(Self::KEPT_KEY_PREFIX))
            .map(|e| e.path())
            .collect()
    }

    fn opens_without_asking(&self, file: &[u8], key: &SecureKey) -> bool {
        let opened = match file.get(4) {
            Some(&3) => unwrap_dpapi(self.dpapi_provider().as_ref(), file, false).ok(),
            Some(&1 | &Self::SEALED_BYTE) => unwrap_tpm(self.tpm_provider().as_ref(), file, false).ok(),
            _ => None,
        };
        opened.is_some_and(|k| match (k.derive(STORE_LABEL, 32), key.derive(STORE_LABEL, 32)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        })
    }

    // PRIVACY: a kept file may hold the only key of a store that is missing now, or an old wrap that still opens the present key. After a change of the protection it goes only when the store is here and the present key opens it.
    fn protection_changed(&self, key: &SecureKey, was_tpm: bool, now: &str) {
        let dropped = self.drop_kept_key_files(key, self.kept_key_files());
        if now != Self::MODE_TPM && (was_tpm || dropped) {
            self.delete_unused_tpm_key();
        }
    }

    // PRIVACY: a kept file that a change of the protection could not delete goes now, by the same rule.
    pub fn store_opened(&self) {
        let st = self.gate.lock().expect("vault gate");
        let Some(key) = &st.key else {
            return;
        };
        let (_, old) = self.kept_by_age();
        if self.drop_kept_key_files(key, old) && st.file_mode != Some(Self::MODE_TPM) {
            self.delete_unused_tpm_key();
        }
    }

    // PRIVACY: the time of a kept file says whether the protection changed after the copy: only then the key file is newer. A rewrite that changes no protection moves the time of the newer copies on; a time in the future, after a crash in between, keeps the file.
    fn kept_by_age(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let time = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
        let written = time(&self.key_file);
        self.kept_key_files().into_iter().partition(|p| match (time(p), written) {
            (Some(copied), Some(written)) => copied >= written,
            _ => true,
        })
    }

    fn mark_copied(&self, files: &[PathBuf]) {
        for p in files {
            let marked = fs::metadata(&self.key_file)
                .and_then(|m| m.modified())
                .and_then(|t| OpenOptions::new().write(true).open(p)?.set_modified(t));
            if let Err(e) = marked {
                Log::warn_err("the time of a kept key file could not be set", &e.to_string());
            }
        }
    }

    fn drop_kept_key_files(&self, key: &SecureKey, kept: Vec<PathBuf>) -> bool {
        let mut dropped = false;
        if !kept.is_empty() {
            let fits = key
                .derive(STORE_LABEL, 32)
                .is_ok_and(|label| matches!(key_fits(&DataPaths::store_db(&self.home), &label), Ok(Some(true))));
            for p in kept.iter().filter(|_| fits) {
                match shred_file_with_retries(p, 5) {
                    Ok(()) => dropped = true,
                    Err(e) => Log::warn_err("a kept key file could not be deleted after the protection changed", &e.to_string()),
                }
            }
            if !fits {
                Log::warn("kept key files stay: the store is missing, or the present key does not open it");
            }
        }
        dropped
    }

    fn delete_unused_tpm_key(&self) {
        let needed = |p: &PathBuf| fs::read(p).map_or(true, |b| b.starts_with(&Self::MAGIC) && b.get(4) == Some(&1));
        if self.kept_key_files().iter().any(needed) || crate::backup::restore::earlier_kept(&self.home) {
            Log::info("TPM key kept: a kept key file needs it");
            return;
        }
        self.delete_own_tpm_key();
    }

    fn keep_before_rewrap(&self, key: &SecureKey) -> io::Result<()> {
        if self.key_file_unkept.load(Ordering::Acquire) {
            self.keep_key_file(key)?;
            self.mark_copied(&self.kept_by_age().0);
            self.key_file_unkept.store(false, Ordering::Release);
        }
        Ok(())
    }

    fn keep_key_file(&self, key: &SecureKey) -> io::Result<()> {
        let bytes = match fs::read(&self.key_file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            r => r?,
        };
        if self.opens_without_asking(&bytes, key)
            || self.kept_key_files().iter().any(|p| fs::read(p).is_ok_and(|b| b == bytes))
        {
            return Ok(());
        }
        let name = format!("{}{}", Self::KEPT_KEY_PREFIX, Utc::now().timestamp_millis());
        let copy = self.key_file.with_file_name(&name);
        let mut f = OpenOptions::new().write(true).create_new(true).open(&copy)?;
        let written = f
            .write_all(&bytes)
            .and_then(|()| f.set_modified(SystemTime::now() + Self::KEPT_AHEAD))
            .and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = written {
            let _ = shred_file(&copy);
            return Err(e);
        }
        Log::warn(&format!("the store is missing, so the recovery code could not be checked; the key file is kept as {name}"));
        Ok(())
    }

    fn recovery_unwrap_counted(
        &self,
        st: &VaultState,
        code: &str,
    ) -> Result<Option<SecureKey>, CryptoError> {
        let now = (st.now)();
        let Some(mut rec) = self.recovery_record(st)? else {
            return Ok(None);
        };
        (rec.failures, rec.locked_until_ms) =
            with_kept_count(&self.recovery_file, (rec.failures, rec.locked_until_ms));
        if UnlockPassword::cap_lockout(&mut rec.locked_until_ms, now) {
            let _ = write_recovery_record(&self.recovery_file, &rec);
        }
        if now.timestamp_millis() < rec.locked_until_ms {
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
            rec.locked_until_ms = UnlockPassword::lockout_until(rec.failures, now);
            let unsaved = write_recovery_record(&self.recovery_file, &rec).is_err();
            keep_count(&self.recovery_file, unsaved.then_some((rec.failures, rec.locked_until_ms)));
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
            keep_count(&self.recovery_file, None);
        }
        Ok(Some(key))
    }

    pub fn unlock_with_recovery_code(&self, code: &str) -> Result<bool, CryptoError> {
        let mut st = self.gate.lock().expect("vault gate");
        let Some(key) = self.recovery_unwrap_counted(&st, code)? else {
            return Ok(false);
        };
        let proven = self.proves_key_of_the_data(&st, &key)?;
        let kept = proven || self.keep_key_file(&key).inspect_err(|e| {
            Log::warn_err("the key file could not be copied, so it is not replaced; the key stays in memory", &e.to_string());
        }).is_ok();
        self.key_file_unkept.store(!kept, Ordering::Release);

        let (copies, _) = self.kept_by_age();
        let _ = self.refresh_unreadable_locked(&mut st);
        let mut configured = (self.settings)().security.key_protection;
        // PRIVACY: settings.json was not checked yet, so a passphrase wrap is kept and dpapi is only the fallback; the guard check finishes a change the user approved.
        if st.file_mode == Some(Self::MODE_PASSPHRASE) {
            configured = Self::MODE_PASSPHRASE.to_string();
        } else if st.file_mode != Some(Self::MODE_DPAPI) && configured == Self::MODE_DPAPI {
            configured = "auto".to_string();
        }
        let mut final_mode = st.file_mode.unwrap_or(Self::MODE_DPAPI);
        match configured.as_str() {
            _ if !kept => {}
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
                final_mode = st.file_mode.unwrap_or(Self::MODE_PASSPHRASE);
            }
            _ => {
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

        self.mark_copied(&copies);
        // PRIVACY: when no new file could be written, the old one counts as ours only if it is whole, belongs to this account and, where it names its TPM key, to this folder; a sealed file has no name.
        if final_mode == Self::MODE_TPM
            && self.check_owner_sid_mismatch().is_ok()
            && let Ok(bytes) = fs::read(&self.key_file)
            && bytes.starts_with(&Self::MAGIC)
            && Self::payload_valid(&bytes, Self::MODE_TPM)
            && Self::tpm_name_in_file(&bytes).is_none_or(|n| n == self.tpm_key_name)
        {
            self.note_own_file(bytes);
        }
        self.wrong_account.store(false, Ordering::Release);
        self.tpm_key_at_risk.store(false, Ordering::Release);
        st.tpm_transient_attempts = 0;
        self.set_loaded_locked(&mut st, key, final_mode);
        self.ensure_owner_sid_written();
        Log::info("data key unlocked with recovery code");
        Ok(true)
    }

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
            self.tpm_key_lost.store(false, Ordering::Release);
            self.tpm_key_at_risk.store(true, Ordering::Release);
            Log::warn("TPM health check failed: key file could not be read");
            return false;
        };
        // LOCK: the gate is free during the TPM calls, which can take seconds; a settings save derives the guard key meanwhile.
        drop(st);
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
        let st = self.gate.lock().expect("vault gate");
        let replaced = st.file_mode != Some(Self::MODE_TPM)
            || fs::read(&self.key_file).is_ok_and(|now| now != bytes);
        if replaced {
            return !self.tpm_key_at_risk.load(Ordering::Acquire);
        }
        let refused = !matches!(
            unwrapped,
            Err(UnwrapTpmErr::Transient(_) | UnwrapTpmErr::Damaged(_))
        );
        self.tpm_key_lost.store(refused && self.is_own_file(&bytes), Ordering::Release);
        match unwrapped {
            Ok(k) => {
                let matched = k
                    .derive("tpm-health-check", 32)
                    .map(|actual| ct_eq(&expected_tag, &actual))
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

    pub fn rewrap_to_passphrase(&self, passphrase: &str) -> Result<(), CryptoError> {
        if !Self::valid_new_passphrase(passphrase) {
            return Err(CryptoError::InvalidArgument(
                "A new passphrase must be 8 to 1024 characters.".to_string(),
            ));
        }
        let mut st = self.gate.lock().expect("vault gate");
        if st.file_mode == Some(Self::MODE_PASSPHRASE) {
            return Err(CryptoError::InvalidState(
                "The key already has a passphrase.".to_string(),
            ));
        }
        let was_tpm = st.file_mode == Some(Self::MODE_TPM);
        {
            let Some(ref key) = st.key else {
                return Err(CryptoError::InvalidState(
                    "Data key not loaded.".to_string(),
                ));
            };
            self.keep_before_rewrap(key)?;
            self.write_wrapped(key, Self::MODE_PASSPHRASE, Some(passphrase))?;
            self.protection_changed(key, was_tpm, Self::MODE_PASSPHRASE);
        }
        st.file_mode = Some(Self::MODE_PASSPHRASE);
        st.pass_failures = 0;
        st.pass_locked_until_ms = 0;
        let _ = remove_file_quiet(&self.throttle_file);
        keep_count(&self.throttle_file, None);
        self.tpm_key_at_risk.store(false, Ordering::Release);
        self.dpapi_fallback_notice.store(false, Ordering::Release);
        Log::info("data key re-wrapped with passphrase (rescue)");
        Ok(())
    }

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
                self.delete_earlier_key_files()?;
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
                self.note_own_file(bytes.clone());
                self.ensure_owner_sid_written();
                Log::info(&format!("data key loaded, protection {mode}"));
                self.reseal_rsa_file_locked(&st);
                if mode == Self::MODE_TPM
                    && let Some(old_name) = Self::tpm_name_in_file(&bytes)
                    && old_name != self.tpm_key_name
                    && let Some(ref k) = st.key
                {
                    let (copies, _) = self.kept_by_age();
                    match self.write_wrapped(k, Self::MODE_TPM, None) {
                        Ok(()) => {
                            self.mark_copied(&copies);
                            Log::info("data key re-wrapped under this folder's TPM key");
                        }
                        Err(e) => Log::warn_err(
                            "TPM key rename failed, old wrap kept",
                            &e.to_string(),
                        ),
                    }
                }
                self.migrate_if_needed_locked(&mut st, false);
                Ok(true)
            }
        }
    }

    pub fn unlock_with_passphrase(&self, passphrase: &str) -> bool {
        self.try_unlock_with_passphrase(passphrase).unwrap_or(false)
    }

    pub fn try_unlock_with_passphrase(&self, passphrase: &str) -> Result<bool, CryptoError> {
        if passphrase.is_empty() {
            return Ok(false);
        }
        let mut st = self.gate.lock().expect("vault gate");
        let now = (st.now)();
        if UnlockPassword::cap_lockout(&mut st.pass_locked_until_ms, now) {
            let _ = write_pass_throttle(&self.throttle_file, st.pass_failures, st.pass_locked_until_ms);
        }
        if now.timestamp_millis() < st.pass_locked_until_ms {
            return Ok(false);
        }
        if st.key.is_none() {
            self.retry_doomed_locked(&mut st)?;
            self.refresh_unreadable_locked(&mut st)?;
        }
        let s = (self.settings)();
        if st.key.is_some() {
            if st.file_mode == Some(Self::MODE_PASSPHRASE) {
                let bytes = fs::read(&self.key_file)?;
                let ok = unwrap_passphrase(&bytes, passphrase, false)
                    .ok()
                    .flatten()
                    .is_some();
                note_passphrase_locked(&mut st, ok, &self.throttle_file);
                if ok {
                    self.ensure_owner_sid_written();
                }
                return Ok(ok);
            }
            if s.security.key_protection == Self::MODE_PASSPHRASE {
                if !Self::valid_new_passphrase(passphrase) {
                    return Ok(false);
                }
                let was_tpm = st.file_mode == Some(Self::MODE_TPM);
                if let Some(k) = &st.key {
                    self.keep_before_rewrap(k)?;
                    self.write_wrapped(k, Self::MODE_PASSPHRASE, Some(passphrase))?;
                    self.protection_changed(k, was_tpm, Self::MODE_PASSPHRASE);
                }
                st.file_mode = Some(Self::MODE_PASSPHRASE);
                self.tpm_key_at_risk.store(false, Ordering::Release);
                Log::info("data key re-wrapped with passphrase");
                return Ok(true);
            }
            return Ok(false);
        }

        if st.file_mode.is_none() {
            if !self.would_create_key(&st) || !Self::valid_new_passphrase(passphrase) {
                return Ok(false);
            }
            let key = SecureKey::random(s.security.memory_isolation)?;
            self.delete_earlier_key_files()?;
            self.write_wrapped(&key, Self::MODE_PASSPHRASE, Some(passphrase))?;
            self.set_loaded_locked(&mut st, key, Self::MODE_PASSPHRASE);
            Log::info("data key created, protection passphrase");
            return Ok(true);
        }

        if st.file_mode != Some(Self::MODE_PASSPHRASE) {
            return Ok(false);
        }
        let bytes = fs::read(&self.key_file)?;
        let unwrapped = unwrap_passphrase(&bytes, passphrase, s.security.memory_isolation)
            .ok()
            .flatten();
        note_passphrase_locked(&mut st, unwrapped.is_some(), &self.throttle_file);
        let Some(key) = unwrapped else {
            Log::info("passphrase unlock failed");
            return Ok(false);
        };
        self.set_loaded_locked(&mut st, key, Self::MODE_PASSPHRASE);
        self.ensure_owner_sid_written();
        Log::info("data key unlocked with passphrase");
        self.migrate_if_needed_locked(&mut st, false);
        Ok(true)
    }

    pub fn migrate_if_needed(&self) {
        let mut st = self.gate.lock().expect("vault gate");
        self.migrate_if_needed_locked(&mut st, false);
    }

    pub fn migrate_approved(&self) {
        let mut st = self.gate.lock().expect("vault gate");
        self.migrate_if_needed_locked(&mut st, true);
    }

    // PRIVACY: a weaker wrap needs approval from the app or the signed baseline; the setting alone may come from an edit of settings.json.
    fn migrate_if_needed_locked(&self, st: &mut VaultState, approved: bool) {
        let Some(ref key) = st.key else {
            return;
        };
        let want_str = (self.settings)().security.key_protection;
        let (want, fell_back_dpapi) = match want_str.as_str() {
            Self::MODE_TPM => (Self::MODE_TPM, false),
            Self::MODE_DPAPI => (Self::MODE_DPAPI, false),
            "auto" if approved && st.file_mode == Some(Self::MODE_PASSPHRASE) => {
                self.resolve_new_mode_detailed("auto", true)
            }
            _ => return,
        };
        if st.file_mode == Some(want) {
            return;
        }
        let prev = st.file_mode;
        if !approved && prev.is_some_and(|m| br_contracts::key_protection_weaker(m, want)) {
            Log::info(&format!(
                "re-wrap to {want} not approved yet, {} kept",
                prev.unwrap_or("none")
            ));
            return;
        }
        let written = self
            .keep_before_rewrap(key)
            .map_err(CryptoError::from)
            .and_then(|()| self.write_wrapped(key, want, None));
        match written {
            Ok(()) => {
                Log::info(&format!(
                    "data key re-wrapped from {} to {want}",
                    prev.unwrap_or("none")
                ));
                self.protection_changed(key, prev == Some(Self::MODE_TPM), want);
                self.tpm_key_at_risk.store(false, Ordering::Release);
                self.dpapi_fallback_notice.store(fell_back_dpapi, Ordering::Release);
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

    // PRIVACY: shred key files and delete the TPM key immediately; if one of them is busy, mark doomed so future operations retry shredding.
    pub fn destroy_key(&self) -> Result<(), CryptoError> {
        let mut st = self.gate.lock().expect("vault gate");
        let file_result = self.shred_key_files(20);
        let _ = remove_file_quiet(&self.owner_file);
        let _ = remove_file_quiet(&self.throttle_file);
        keep_count(&self.throttle_file, None);
        keep_count(&self.recovery_file, None);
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
                    "data key removed from memory and TPM, but a file in keys could not be deleted (in use)",
                    &e.to_string(),
                );
                Err(CryptoError::Io(e))
            }
        }
    }

    fn shred_key_files(&self, attempts: u32) -> io::Result<()> {
        let mut result = Ok(());
        for p in [self.key_file.clone(), self.recovery_file.clone()].into_iter().chain(self.kept_key_files()) {
            result = result.and(shred_file_with_retries(&p, attempts));
        }
        result
    }

    // PRIVACY: called before a new data key is written, so neither the code nor a kept file of an earlier key lies next to it.
    fn delete_earlier_key_files(&self) -> io::Result<()> {
        self.shred_key_files(1).inspect_err(|e| {
            Log::warn_err("no new data key: a file of an earlier key could not be deleted (in use)", &e.to_string());
        })
    }

    fn retry_doomed_locked(&self, st: &mut VaultState) -> Result<(), CryptoError> {
        if !st.doomed {
            return Ok(());
        }
        self.shred_key_files(1)?;
        st.doomed = false;
        st.file_mode = None;
        Log::info("old data key files deleted");
        Ok(())
    }

    pub fn derive(&self, label: &str) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let st = self.gate.lock().expect("vault gate");
        let Some(ref k) = st.key else {
            return Err(CryptoError::InvalidState(
                "Data key not loaded.".to_string(),
            ));
        };
        k.derive(label, 32)
    }

    // PRIVACY: only for the first, encrypted block of a backup: a TPM key cannot be read out, so a restore on another PC needs the data key itself.
    pub(crate) fn key_for_backup(&self) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let st = self.gate.lock().expect("vault gate");
        let Some(ref k) = st.key else {
            return Err(CryptoError::InvalidState("Data key not loaded.".to_string()));
        };
        k.use_key(|k| Zeroizing::new(k.to_vec()))
    }

    // PRIVACY: a restored key gets a new wrap for this PC (TPM, else the Windows account) before it is written anywhere.
    pub(crate) fn adopt_restored_key(&self, key: &[u8]) -> Result<(), CryptoError> {
        let mut st = self.gate.lock().expect("vault gate");
        if st.key.is_some() || st.file_mode.is_some() {
            return Err(CryptoError::InvalidState("This folder has a data key already.".to_string()));
        }
        let key = SecureKey::new(key, (self.settings)().security.memory_isolation)?;
        let mut mode = self.resolve_new_mode("auto", true);
        if mode == Self::MODE_TPM
            && let Err(e) = self.write_wrapped(&key, mode, None)
        {
            Log::warn_err("restore: TPM wrap failed, the Windows account protects the key", &e.to_string());
            mode = Self::MODE_DPAPI;
        }
        if mode == Self::MODE_DPAPI {
            self.write_wrapped(&key, mode, None)?;
        }
        self.set_loaded_locked(&mut st, key, mode);
        Log::info(&format!("restored data key wrapped for this PC, protection {mode}"));
        Ok(())
    }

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

    pub fn argon(
        passphrase: &str,
        salt: &[u8],
        mem_kib: i32,
        passes: i32,
        lanes: i32,
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        // PRIVACY: the values stand in key files, and a restored key file comes from outside; they are limited before memory is taken.
        if !(8..=ARGON_MOST_KIB).contains(&mem_kib) || !(1..=64).contains(&passes) || !(1..=16).contains(&lanes) {
            return Err(CryptoError::Cryptographic("Argon2 params out of range".to_string()));
        }
        let params = Params::new(mem_kib as u32, passes as u32, lanes as u32, Some(32))
            .map_err(|e| CryptoError::Cryptographic(format!("Argon2 params invalid: {e}")))?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut out = Zeroizing::new(vec![0u8; 32]);
        argon2
            .hash_password_into(passphrase.as_bytes(), salt, &mut out)
            .map_err(|e| CryptoError::Cryptographic(format!("Argon2id failed: {e}")))?;
        Ok(out)
    }

    fn refresh_unreadable_locked(&self, st: &mut VaultState) -> Result<(), CryptoError> {
        // PRIVACY: a key file that came back while the agent runs is read too, so that no new key replaces it. One that is still to be deleted is not.
        if st.doomed || !matches!(st.file_mode, None | Some(Self::MODE_UNREADABLE)) {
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
        let _ = atomic_file::write_secret(&self.owner_file, sid.as_bytes(), true, win32::move_replace);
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

        atomic_file::write_secret(&self.key_file, &file, true, |tmp, to| {
            if mode == Self::MODE_PASSPHRASE && !opens_with(tmp, passphrase.unwrap_or_default(), key) {
                return Err(std::io::Error::other("The new key file could not be read back; the old protection stays."));
            }
            win32::move_durable(tmp, to)
        })?;
        self.note_own_file(file);
        self.write_owner_sid();
        Ok(())
    }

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
        let (copies, _) = self.kept_by_age();
        match self.write_wrapped(key, Self::MODE_TPM, None) {
            Ok(()) => {
                self.mark_copied(&copies);
                let sealed = fs::read(&self.key_file)
                    .map(|b| b.get(4) == Some(&Self::SEALED_BYTE))
                    .unwrap_or(false);
                if sealed {
                    self.delete_unused_tpm_key();
                    Log::info("data key resealed in the TPM (RSA key wrap removed)");
                }
            }
            Err(e) => Log::warn(&format!("TPM reseal failed, RSA key wrap kept: {e}")),
        }
    }
}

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

fn probe_with_logon_retry(
    hello: &dyn HelloProvider,
    delay: Duration,
    available: &AtomicBool,
    checked: &AtomicBool,
) -> bool {
    let mut ok = hello.check_availability().is_verified();
    if !ok {
        thread::sleep(delay);
        ok = hello.check_availability().is_verified();
    }
    available.store(ok, Ordering::Release);
    checked.store(true, Ordering::Release);
    ok
}

fn note_passphrase_locked(st: &mut VaultState, ok: bool, throttle_file: &Path) {
    if ok {
        let had = st.pass_failures != 0 || st.pass_locked_until_ms != 0;
        st.pass_failures = 0;
        st.pass_locked_until_ms = 0;
        if had {
            let _ = remove_file_quiet(throttle_file);
            keep_count(throttle_file, None);
        }
        return;
    }
    st.pass_failures += 1;
    if st.pass_failures >= UnlockPassword::FREE_TRIES {
        st.pass_locked_until_ms = UnlockPassword::lockout_until(st.pass_failures, (st.now)());
        Log::info(&format!(
            "passphrase wrong ({} in a row), tries paused",
            st.pass_failures
        ));
    }
    let unsaved = write_pass_throttle(throttle_file, st.pass_failures, st.pass_locked_until_ms).is_err();
    keep_count(throttle_file, unsaved.then_some((st.pass_failures, st.pass_locked_until_ms)));
}

// PRIVACY: while another program holds a file, the wrong tries are kept in a second file next to it, so that a restart does not give new tries.
pub(crate) fn keep_count(file: &Path, unsaved: Option<(i32, i64)>) {
    let tries = with_suffix(file, ".tries");
    let res = match unsaved {
        Some((failures, until)) => write_pass_throttle(&tries, failures, until),
        None if tries.exists() => fs::remove_file(&tries),
        None => Ok(()),
    };
    if let Err(e) = res {
        Log::warn_err("wrong tries not written", &format!("{:?}", e.kind()));
    }
}

pub(crate) fn with_kept_count(file: &Path, (failures, until): (i32, i64)) -> (i32, i64) {
    let kept = kept_tries(&with_suffix(file, ".tries"));
    (failures.max(kept.0), until.max(kept.1))
}

// PRIVACY: a count file that another program holds must not give new free tries. No file means that nothing was counted, as in a new install.
fn kept_tries(path: &Path) -> (i32, i64) {
    match fs::read(path) {
        Ok(b) => parse_pass_throttle(&b).unwrap_or((0, 0)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (0, 0),
        Err(e) => {
            Log::warn_err("count of wrong tries not read", &e.to_string());
            (UnlockPassword::FREE_TRIES, 0)
        }
    }
}

fn parse_pass_throttle(b: &[u8]) -> Option<(i32, i64)> {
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
    atomic_file::write_secret(path, &b, true, win32::move_replace)
}

// PRIVACY: the count of failed tries at the end changes without a new code, so it is not part of the comparison.
pub(crate) fn recovery_identity(file: &[u8]) -> &[u8] {
    if parse_recovery_record(file).is_some() { &file[..92] } else { file }
}

fn read_recovery_record(path: &Path) -> io::Result<Option<RecoveryRecord>> {
    match fs::read(path) {
        Ok(b) => Ok(parse_recovery_record(&b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn parse_recovery_record(b: &[u8]) -> Option<RecoveryRecord> {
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

    atomic_file::write_secret(path, &b, true, win32::move_durable)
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
    let meta = fs::metadata(path)?;
    let mut access = meta.permissions();
    if access.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        access.set_readonly(false);
        fs::set_permissions(path, access)?;
    }
    let len = meta.len() as usize;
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

enum ModeReadError {
    Io(io::Error),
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

// PRIVACY: the old wrap is replaced only after the new file was read from disk and gave back the same key.
fn opens_with(path: &Path, passphrase: &str, key: &SecureKey) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let Ok(Some(back)) = unwrap_passphrase(&bytes, passphrase, false) else {
        return false;
    };
    back.use_key(|b| key.use_key(|k| b == k)).and_then(|r| r).unwrap_or(false)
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

#[cfg(test)]
mod read_back_tests {
    use super::*;

    #[test]
    fn only_a_file_that_gives_back_the_key_replaces_the_old_one_g6() {
        let _why = br_testwhy::why!("G6: the new passphrase file replaced the old key file and the TPM key was deleted without reading the new file back; a damaged file would have lost the history");
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        fs::create_dir_all(&base).unwrap();
        let path = base.join(format!("br-readback-{}", std::process::id()));
        let key = SecureKey::random(false).unwrap();
        let mut file = KeyVault::MAGIC.to_vec();
        file.push(2);
        file.extend(wrap_passphrase(&key, "right-pass", 8192, 1, 1).unwrap());
        fs::write(&path, &file).unwrap();
        assert!(opens_with(&path, "right-pass", &key));
        assert!(!opens_with(&path, "other-pass", &key));
        assert!(!opens_with(&path, "right-pass", &SecureKey::random(false).unwrap()));
        let last = file.len() - 1;
        file[last] ^= 1;
        fs::write(&path, &file).unwrap();
        assert!(!opens_with(&path, "right-pass", &key), "a damaged file");
        fs::write(&path, &file[..last]).unwrap();
        assert!(!opens_with(&path, "right-pass", &key), "a cut file");
        fs::remove_file(&path).unwrap();
        assert!(!opens_with(&path, "right-pass", &key), "no file");
    }
}
