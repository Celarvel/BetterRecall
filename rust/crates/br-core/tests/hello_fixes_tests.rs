// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.2 Hello/TPM fixes (b5): TPM error classes and retry cap, rescue re-wrap, recovery code,
//! owner SID, purge window without Hello, passphrase throttle persistence, DPAPI fallback notice.

mod common;

use std::collections::HashSet;
use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use br_contracts::{DataPaths, Envelope, Settings};
use br_core::crypto::{
    CryptoError, DpapiProvider, HelloVerifyResult, KeyVault, TpmProvider, UnlockPassword,
};
use br_core::{CancelToken, CommandProcessor, win32};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use common::TempHome;
use common::ports::PortFixture;

const SID_A: &str = "S-1-5-21-1000-1000-1000-1001";
const SID_B: &str = "S-1-5-21-1000-1000-1000-1002";

#[derive(Default)]
struct FakeTpm {
    keys: Mutex<HashSet<String>>,
    deleted: Mutex<Vec<String>>,
    fail_next: Mutex<u32>,
    fail_code: Mutex<i32>,
    ensure_fails: Mutex<Option<i32>>,
    decrypts: AtomicU32,
}

impl FakeTpm {
    fn fail(&self, code: i32, times: u32) {
        *self.fail_code.lock().unwrap() = code;
        *self.fail_next.lock().unwrap() = times;
    }
}

impl TpmProvider for FakeTpm {
    fn provider_available(&self) -> bool {
        self.ensure_fails.lock().unwrap().is_none()
    }
    fn ensure_key(&self, name: &str) -> Result<(), i32> {
        if let Some(hr) = *self.ensure_fails.lock().unwrap() {
            return Err(hr);
        }
        self.keys.lock().unwrap().insert(name.to_string());
        Ok(())
    }
    fn encrypt(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>, i32> {
        self.keys.lock().unwrap().insert(name.to_string());
        Ok(plain.iter().map(|b| b ^ 0x5A).collect())
    }
    fn decrypt(&self, _name: &str, wrapped: &[u8]) -> Result<Vec<u8>, i32> {
        self.decrypts.fetch_add(1, Ordering::SeqCst);
        {
            let mut n = self.fail_next.lock().unwrap();
            if *n > 0 {
                *n -= 1;
                return Err(*self.fail_code.lock().unwrap());
            }
        }
        Ok(wrapped.iter().map(|b| b ^ 0x5A).collect())
    }
    fn delete_key(&self, name: &str) -> Result<(), i32> {
        self.keys.lock().unwrap().remove(name);
        self.deleted.lock().unwrap().push(name.to_string());
        Ok(())
    }
}

struct FakeDpapi;

impl DpapiProvider for FakeDpapi {
    fn protect(&self, data: &[u8], _description: &str) -> Result<Vec<u8>, u32> {
        Ok(data.iter().map(|b| b ^ 0xA5).collect())
    }
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, u32> {
        Ok(blob.iter().map(|b| b ^ 0xA5).collect())
    }
}

fn settings_with(mode: &str) -> impl Fn() -> Settings + Send + Sync + 'static {
    let mut s = Settings::default();
    s.security.key_protection = mode.to_string();
    move || s.clone()
}

type Clock = Arc<Mutex<DateTime<Utc>>>;

fn vault(home: &TempHome, mode: &str, tpm: &Arc<FakeTpm>, sid: &'static str, clock: &Clock) -> KeyVault {
    let v = KeyVault::new(home.path(), settings_with(mode), None, false);
    v.set_tpm_provider_for_test(tpm.clone());
    v.set_dpapi_provider_for_test(Arc::new(FakeDpapi));
    v.set_sid_provider_for_test(move || Some(sid.to_string()));
    v.set_keylost_retry_delay_for_test(Duration::ZERO);
    v.set_hello_retry_delay_for_test(Duration::ZERO);
    v.set_argon_params_for_test(8192, 1, 1);
    let c = clock.clone();
    v.set_now_for_test(move || *c.lock().unwrap());
    v
}

fn clock() -> Clock {
    Arc::new(Mutex::new(Utc::now()))
}

fn fingerprint(v: &KeyVault) -> Vec<u8> {
    v.derive("b5-test").expect("key loaded").to_vec()
}

#[test]
fn tpm_codes_match_windows_sdk() {
    let _why = br_testwhy::why!("documented: TPM HRESULT constants and transient vs permanent classification must match Windows SDK values so retry logic is exact (agents.md 3.4)");
    use windows::Win32::Foundation as F;
    let pairs: &[(i32, windows::core::HRESULT, bool)] = &[
        (win32::NTE_DEVICE_NOT_READY, F::NTE_DEVICE_NOT_READY, true),
        (win32::TPM_20_E_INITIALIZE, F::TPM_20_E_INITIALIZE, true),
        (win32::TPM_E_RETRY, F::TPM_E_RETRY, true),
        (win32::TPM_E_DOING_SELFTEST, F::TPM_E_DOING_SELFTEST, true),
        (win32::TPM_E_DEFEND_LOCK_RUNNING, F::TPM_E_DEFEND_LOCK_RUNNING, true),
        (win32::TPM_20_E_CONTEXT_GAP, F::TPM_20_E_CONTEXT_GAP, true),
        (win32::TPM_20_E_OBJECT_MEMORY, F::TPM_20_E_OBJECT_MEMORY, true),
        (win32::TPM_20_E_SESSION_MEMORY, F::TPM_20_E_SESSION_MEMORY, true),
        (win32::TPM_20_E_MEMORY, F::TPM_20_E_MEMORY, true),
        (win32::TPM_20_E_YIELDED, F::TPM_20_E_YIELDED, true),
        (win32::TPM_20_E_TESTING, F::TPM_20_E_TESTING, true),
        (win32::TPM_20_E_NV_RATE, F::TPM_20_E_NV_RATE, true),
        (win32::TPM_20_E_LOCKOUT, F::TPM_20_E_LOCKOUT, true),
        (win32::TPM_20_E_RETRY, F::TPM_20_E_RETRY, true),
        (win32::TBS_E_SERVICE_NOT_RUNNING, F::TBS_E_SERVICE_NOT_RUNNING, true),
        (win32::TBS_E_TOO_MANY_TBS_CONTEXTS, F::TBS_E_TOO_MANY_TBS_CONTEXTS, true),
        (win32::TBS_E_TOO_MANY_RESOURCES, F::TBS_E_TOO_MANY_RESOURCES, true),
        (win32::TBS_E_SERVICE_START_PENDING, F::TBS_E_SERVICE_START_PENDING, true),
        (win32::TBS_E_COMMAND_CANCELED, F::TBS_E_COMMAND_CANCELED, true),
        (win32::TBSIMP_E_SCHEDULER_NOT_RUNNING, F::TBSIMP_E_SCHEDULER_NOT_RUNNING, true),
        (win32::TBSIMP_E_COMMAND_CANCELED, F::TBSIMP_E_COMMAND_CANCELED, true),
        (win32::TBSIMP_E_NOT_ENOUGH_TPM_CONTEXTS, F::TBSIMP_E_NOT_ENOUGH_TPM_CONTEXTS, true),
        (win32::TBSIMP_E_TOO_MANY_TBS_CONTEXTS, F::TBSIMP_E_TOO_MANY_TBS_CONTEXTS, true),
        (win32::TBSIMP_E_TOO_MANY_RESOURCES, F::TBSIMP_E_TOO_MANY_RESOURCES, true),
        (win32::TPM_E_PCP_DEVICE_NOT_READY, F::TPM_E_PCP_DEVICE_NOT_READY, true),
        (win32::TPM_E_LOCKED_OUT, F::TPM_E_LOCKED_OUT, true),
        (win32::TPM_20_E_INTEGRITY, F::TPM_20_E_INTEGRITY, false),
        (win32::TPM_E_COMMAND_BLOCKED, F::TPM_E_COMMAND_BLOCKED, false),
        (win32::TBS_E_TPM_NOT_FOUND, F::TBS_E_TPM_NOT_FOUND, false),
        (win32::TBS_E_SERVICE_DISABLED, F::TBS_E_SERVICE_DISABLED, false),
        (win32::TPM_E_PCP_AUTHENTICATION_FAILED, F::TPM_E_PCP_AUTHENTICATION_FAILED, false),
        (win32::TPM_E_PCP_VALIDATION_FAILED, F::TPM_E_PCP_VALIDATION_FAILED, false),
        (win32::TPM_E_PCP_WRONG_PARENT, F::TPM_E_PCP_WRONG_PARENT, false),
        (win32::NTE_BAD_KEYSET, F::NTE_BAD_KEYSET, false),
    ];
    for &(ours, sdk, transient) in pairs {
        assert_eq!(ours, sdk.0, "value 0x{:08X}", ours as u32);
        assert_eq!(transient, KeyVault::tpm_transient(ours), "class of 0x{:08X}", ours as u32);
    }
}

#[test]
fn transient_tpm_errors_retry_until_cap_then_keylost() {
    let _why = br_testwhy::why!("documented: transient TPM unwrap errors retry up to 5 times (~2.5 min) before reporting keylost with the TPM error code (agents.md 3.4)");
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let v = vault(&h, "tpm", &tpm, SID_A, &c);
    assert!(v.try_load_silent().unwrap());
    assert_eq!(KeyVault::MODE_TPM, v.protection());
    let fp = fingerprint(&v);

    let v2 = vault(&h, "tpm", &tpm, SID_A, &c);
    tpm.fail(win32::TPM_E_RETRY, u32::MAX);
    for i in 1..KeyVault::TPM_TRANSIENT_MAX_RETRIES {
        match v2.try_load_silent() {
            Err(CryptoError::Cryptographic(m)) => assert!(m.contains("transient"), "try {i}: {m}"),
            other => panic!("try {i}: expected transient error, got {other:?}"),
        }
    }
    match v2.try_load_silent() {
        Err(CryptoError::KeyLost(m)) => {
            assert_eq!(KeyVault::tpm_key_lost_message(win32::TPM_E_RETRY), m)
        }
        other => panic!("expected keylost at the cap, got {other:?}"),
    }

    let v3 = vault(&h, "tpm", &tpm, SID_A, &c);
    tpm.fail(win32::TBS_E_SERVICE_START_PENDING, 2);
    assert!(v3.try_load_silent().is_err());
    assert!(v3.try_load_silent().is_err());
    assert!(v3.try_load_silent().unwrap());
    assert_eq!(fp, fingerprint(&v3));
}

#[test]
fn permanent_tpm_error_is_retried_once_before_keylost() {
    let _why = br_testwhy::why!("documented: permanent TPM errors retry once after 500 ms before reporting keylost with HRESULT code (agents.md 3.4)");
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let v = vault(&h, "tpm", &tpm, SID_A, &c);
    assert!(v.try_load_silent().unwrap());
    let fp = fingerprint(&v);

    let v2 = vault(&h, "tpm", &tpm, SID_A, &c);
    tpm.decrypts.store(0, Ordering::SeqCst);
    tpm.fail(win32::NTE_BAD_KEYSET, 1);
    assert!(v2.try_load_silent().unwrap());
    assert_eq!(2, tpm.decrypts.load(Ordering::SeqCst));
    assert_eq!(fp, fingerprint(&v2));

    let v3 = vault(&h, "tpm", &tpm, SID_A, &c);
    tpm.decrypts.store(0, Ordering::SeqCst);
    tpm.fail(win32::TPM_E_PCP_WRONG_PARENT, 2);
    match v3.try_load_silent() {
        Err(CryptoError::KeyLost(m)) => {
            assert_eq!(KeyVault::tpm_key_lost_message(win32::TPM_E_PCP_WRONG_PARENT), m);
            assert!(m.contains("0x8029040E"), "{m}");
        }
        other => panic!("expected keylost, got {other:?}"),
    }
    assert_eq!(2, tpm.decrypts.load(Ordering::SeqCst));
}

#[test]
fn tpm_health_check_flags_risk_and_rescue_rewraps_to_passphrase() {
    let _why = br_testwhy::why!("documented: daily TPM health check raises tpm-key-at-risk while keeping key in RAM, and passphrase rescue rewraps to passphrase (agents.md 3.4)");
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let v = vault(&h, "tpm", &tpm, SID_A, &c);
    assert!(v.try_load_silent().unwrap());
    let fp = fingerprint(&v);
    assert!(v.check_tpm_health());
    assert!(!v.tpm_key_at_risk());

    tpm.fail(win32::NTE_BAD_KEYSET, u32::MAX);
    assert!(!v.check_tpm_health());
    assert!(v.tpm_key_at_risk());
    assert!(v.key_loaded(), "the key stays in RAM");

    assert!(matches!(
        v.rewrap_to_passphrase("short"),
        Err(CryptoError::InvalidArgument(_))
    ));
    v.rewrap_to_passphrase("rescue-passphrase-1").unwrap();
    assert!(!v.tpm_key_at_risk());
    assert_eq!(KeyVault::MODE_PASSPHRASE, v.protection());
    let own = KeyVault::tpm_key_name_for(h.path());
    assert_eq!(vec![own], *tpm.deleted.lock().unwrap(), "the old TPM key is deleted");

    let v2 = vault(&h, "passphrase", &tpm, SID_A, &c);
    assert!(v2.needs_passphrase());
    assert!(!v2.unlock_with_passphrase("wrong-passphrase-1"));
    assert!(v2.unlock_with_passphrase("rescue-passphrase-1"));
    assert_eq!(fp, fingerprint(&v2));

    assert!(v2.check_tpm_health());
    assert!(!v2.tpm_key_at_risk());
}

#[test]
fn copied_data_folder_rewraps_but_keeps_the_original_tpm_key() {
    let _why = br_testwhy::why!("29a8ddf: copying a data folder rewraps under the copy's own scoped TPM key name without deleting the original folder's TPM key (agents.md 3.4, 5)");
    let h1 = TempHome::new(None);
    let h2 = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let v1 = vault(&h1, "tpm", &tpm, SID_A, &c);
    assert!(v1.try_load_silent().unwrap());
    let fp = fingerprint(&v1);
    let src = DataPaths::key_file(h1.path());
    let dst = DataPaths::key_file(h2.path());
    fs::create_dir_all(dst.parent().unwrap()).unwrap();
    fs::copy(&src, &dst).unwrap();

    let v2 = vault(&h2, "tpm", &tpm, SID_A, &c);
    assert!(v2.try_load_silent().unwrap());
    assert_eq!(fp, fingerprint(&v2));
    let name2 = KeyVault::tpm_name_in_file(&fs::read(&dst).unwrap()).unwrap();
    assert_eq!(KeyVault::tpm_key_name_for(h2.path()), name2, "copy re-wrapped under its own key");
    assert!(tpm.deleted.lock().unwrap().is_empty(), "original folder's key kept");

    let v1b = vault(&h1, "tpm", &tpm, SID_A, &c);
    assert!(v1b.try_load_silent().unwrap());
    assert_eq!(fp, fingerprint(&v1b));
}

#[test]
fn recovery_code_create_use_replace_remove() {
    let _why = br_testwhy::why!("documented: recovery code uses 30-char 6x5 32-letter alphabet (no 0/1/I/O), requires loaded key to create, unlocks store and shreds on remove (agents.md 3.4)");
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(matches!(v.create_recovery_code(), Err(CryptoError::InvalidState(_))));
    assert!(v.try_load_silent().unwrap());
    let fp = fingerprint(&v);
    assert!(!v.has_recovery_code().unwrap());

    let code1 = v.create_recovery_code().unwrap();
    let groups: Vec<&str> = code1.split('-').collect();
    assert_eq!(6, groups.len(), "{code1}");
    for g in &groups {
        assert_eq!(5, g.len(), "{code1}");
        assert!(
            g.bytes().all(|b| b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(&b)),
            "{code1}"
        );
    }
    assert!(v.has_recovery_code().unwrap());
    assert!(DataPaths::recovery_key_file(h.path()).exists());

    let code2 = v.create_recovery_code().unwrap();
    assert_ne!(code1, code2);

    fs::remove_file(DataPaths::key_file(h.path())).unwrap();
    let v2 = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(!v2.unlock_with_recovery_code(&code1).unwrap());
    assert!(!v2.key_loaded());
    let typed = format!(" {} ", code2.to_lowercase().replace('-', " "));
    assert!(v2.unlock_with_recovery_code(&typed).unwrap());
    assert_eq!(fp, fingerprint(&v2));
    assert!(DataPaths::key_file(h.path()).exists(), "primary wrap restored");
    let v3 = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(v3.try_load_silent().unwrap());
    assert_eq!(fp, fingerprint(&v3));

    v3.remove_recovery_code().unwrap();
    assert!(!v3.has_recovery_code().unwrap());
    assert!(!DataPaths::recovery_key_file(h.path()).exists());
    let v4 = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(!v4.unlock_with_recovery_code(&code2).unwrap());
    assert_eq!(0, v4.recovery_retry_after_seconds());
}

#[test]
fn recovery_code_wrong_tries_throttle_and_survive_restart() {
    let _why = br_testwhy::why!("documented: wrong recovery code attempts throttle with 30 s doubling backoff persisted in keys/recovery.bin across restart (agents.md 3.4)");
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(v.try_load_silent().unwrap());
    let code = v.create_recovery_code().unwrap();

    let v2 = vault(&h, "dpapi", &tpm, SID_A, &c);
    for _ in 0..UnlockPassword::FREE_TRIES {
        assert!(!v2.unlock_with_recovery_code("AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA").unwrap());
    }
    let wait = v2.recovery_retry_after_seconds();
    assert!((1..=30).contains(&wait), "wait {wait}");
    assert!(!v2.unlock_with_recovery_code(&code).unwrap(), "locked even for the right code");

    let v3 = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(v3.recovery_retry_after_seconds() > 0);
    assert!(!v3.unlock_with_recovery_code(&code).unwrap());

    *c.lock().unwrap() += ChronoDuration::seconds(31);
    assert_eq!(0, v3.recovery_retry_after_seconds());
    assert!(v3.unlock_with_recovery_code(&code).unwrap());
    assert!(v3.key_loaded());
}

#[test]
fn passphrase_throttle_survives_restart() {
    let _why = br_testwhy::why!("documented: key passphrase lockout persists in keys/passphrase-throttle.bin across restart so restarting cannot bypass backoff (agents.md 3.4)");
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let v = vault(&h, "passphrase", &tpm, SID_A, &c);
    assert!(v.unlock_with_passphrase("good-passphrase-1"));

    let v2 = vault(&h, "passphrase", &tpm, SID_A, &c);
    let mut tries = 0;
    while v2.passphrase_retry_after_seconds() == 0 {
        assert!(!v2.unlock_with_passphrase("bad-passphrase-1"));
        tries += 1;
        assert!(tries <= 20, "never throttled");
    }
    let wait = v2.passphrase_retry_after_seconds();
    assert!(DataPaths::passphrase_throttle_file(h.path()).exists());

    let v3 = vault(&h, "passphrase", &tpm, SID_A, &c);
    let wait3 = v3.passphrase_retry_after_seconds();
    assert!(wait3 > 0 && wait3 <= wait, "restart kept {wait3}, had {wait}");
    assert!(!v3.unlock_with_passphrase("good-passphrase-1"), "still locked");

    *c.lock().unwrap() += ChronoDuration::seconds(i64::from(wait3) + 1);
    assert!(v3.unlock_with_passphrase("good-passphrase-1"));
}

#[test]
fn a_held_count_of_wrong_tries_gives_no_free_tries_st6() {
    use std::os::windows::fs::OpenOptionsExt;
    let _why = br_testwhy::why!("ST-6: a program that kept the file with the count of wrong passphrases open while the agent restarted got five free tries again; a file that cannot be read counts as if they were used, a missing one as none");
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    assert!(vault(&h, "passphrase", &tpm, SID_A, &c).unlock_with_passphrase("good-passphrase-1"));
    let fresh = vault(&h, "passphrase", &tpm, SID_A, &c);
    assert!(!fresh.unlock_with_passphrase("bad-passphrase-1"));
    assert_eq!(0, fresh.passphrase_retry_after_seconds(), "no file: the first tries are free");

    let file = DataPaths::passphrase_throttle_file(h.path());
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
    let v = vault(&h, "passphrase", &tpm, SID_A, &c);
    assert_eq!(0, v.passphrase_retry_after_seconds(), "the right passphrase can still be entered");
    assert!(!v.unlock_with_passphrase("bad-passphrase-1"));
    assert!(v.passphrase_retry_after_seconds() > 0);
    drop(held);
}

#[test]
fn owner_sid_mismatch_reports_wrong_account() {
    let _why = br_testwhy::why!("documented: keys/owner.sid records creator SID and opening under another Windows account fails closed with ERR_WRONG_ACCOUNT (agents.md 3.4)");
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(v.try_load_silent().unwrap());
    let owner = DataPaths::key_owner_file(h.path());
    assert_eq!(SID_A, fs::read_to_string(&owner).unwrap().trim());

    let other = vault(&h, "dpapi", &tpm, SID_B, &c);
    match other.try_load_silent() {
        Err(CryptoError::KeyLost(m)) => assert_eq!(KeyVault::ERR_WRONG_ACCOUNT, m),
        res => panic!("expected wrong account, got {res:?}"),
    }
    assert!(other.wrong_account());
    assert!(!other.key_loaded());

    let same = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(same.try_load_silent().unwrap());
    assert!(!same.wrong_account());

    fs::remove_file(&owner).unwrap();
    let old = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(old.try_load_silent().unwrap());
    assert_eq!(SID_A, fs::read_to_string(&owner).unwrap().trim());
}

#[test]
fn auto_dpapi_fallback_notice_shows_once() {
    let _why = br_testwhy::why!("documented: auto keyProtection falling back from TPM to DPAPI raises key-protection-dpapi notice once until dismissed (agents.md 2.2, 3.4)");
    let c = clock();
    let h1 = TempHome::new(None);
    let tpm_ok = Arc::new(FakeTpm::default());
    let v1 = vault(&h1, "auto", &tpm_ok, SID_A, &c);
    assert!(v1.try_load_silent().unwrap());
    assert_eq!(KeyVault::MODE_TPM, v1.protection());
    assert!(!v1.dpapi_fallback_notice());

    let h2 = TempHome::new(None);
    let tpm_bad = Arc::new(FakeTpm::default());
    *tpm_bad.ensure_fails.lock().unwrap() = Some(win32::TBS_E_TPM_NOT_FOUND);
    let v2 = vault(&h2, "auto", &tpm_bad, SID_A, &c);
    assert!(v2.try_load_silent().unwrap());
    assert_eq!(KeyVault::MODE_DPAPI, v2.protection());
    assert!(v2.dpapi_fallback_notice());
    v2.dismiss_dpapi_fallback_notice();
    assert!(!v2.dpapi_fallback_notice());

    let v3 = vault(&h2, "auto", &tpm_bad, SID_A, &c);
    assert!(v3.try_load_silent().unwrap());
    assert!(!v3.dpapi_fallback_notice());

    let h4 = TempHome::new(None);
    let v4 = vault(&h4, "dpapi", &tpm_bad, SID_A, &c);
    assert!(v4.try_load_silent().unwrap());
    assert!(!v4.dpapi_fallback_notice());
}

#[test]
fn hello_results_have_distinct_texts() {
    let _why = br_testwhy::why!("documented: HelloVerifyResult classifies unavailable vs transient/cancel states for no-Hello fallback and maps to distinct plain messages (agents.md 3.4)");
    use HelloVerifyResult as R;
    assert_eq!(None, R::Verified.error_text());
    for r in [R::DeviceNotPresent, R::NotConfiguredForUser, R::DisabledByPolicy] {
        assert!(r.is_unavailable(), "{r:?}");
    }
    for r in [R::Verified, R::DeviceBusy, R::RetriesExhausted, R::Canceled, R::TimedOut, R::Error] {
        assert!(!r.is_unavailable(), "{r:?}");
    }
    let texts: HashSet<&str> = [
        R::NotConfiguredForUser,
        R::DisabledByPolicy,
        R::DeviceBusy,
        R::RetriesExhausted,
        R::Canceled,
        R::TimedOut,
    ]
    .iter()
    .map(|r| r.error_text().unwrap())
    .collect();
    assert_eq!(6, texts.len());
    assert_eq!(R::DeviceNotPresent.error_text(), R::NotConfiguredForUser.error_text());
}

#[test]
fn logon_hello_probe_retries_once() {
    let _why = br_testwhy::why!("documented: Hello availability probe retries once at logon before declaring Windows Hello unavailable (agents.md 3.4)");
    struct Flaky(AtomicU32);
    impl br_core::crypto::HelloProvider for Flaky {
        fn check_availability(&self) -> HelloVerifyResult {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                HelloVerifyResult::DeviceBusy
            } else {
                HelloVerifyResult::Verified
            }
        }
        fn verify(
            &self,
            _hwnd: isize,
            _message: &str,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> HelloVerifyResult {
            HelloVerifyResult::Verified
        }
    }
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let v = vault(&h, "dpapi", &tpm, SID_A, &clock());
    let p = Arc::new(Flaky(AtomicU32::new(0)));
    v.set_hello_provider_for_test(p.clone());
    assert!(v.probe_hello_with_logon_retry());
    assert_eq!(2, p.0.load(Ordering::SeqCst));
    assert!(v.hello_available() && v.hello_checked());
}

#[test]
fn no_hello_purge_window_password_or_typed_delete() {
    let _why = br_testwhy::why!("V30 (159fd02), S17-4-02 (bcd1132): without Hello, empty unlock opens 60 s purge all DELETE window, password path handles NBSP safely, and bare purge all asks DELETE");
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts {
        key_protection: "passphrase",
        hello_available: false,
        load_silent: false,
        store_open: false,
        ..Default::default()
    });
    assert!(f.vault.unlock_with_passphrase("original-passphrase-123"));
    let home_path = f.home.path().to_path_buf();
    let settings2 = Arc::new(br_core::SettingsStore::load(&home_path));
    let s_clone = settings2.clone();
    let vault2 = Arc::new(KeyVault::new(&home_path, move || s_clone.current(), None, false));
    vault2.set_hello_available_for_test(false);
    assert!(!vault2.try_load_silent().unwrap());

    let agent = Arc::new(common::a3::FakeAgent::new());
    agent.unlocked.store(false, Ordering::Release);
    agent.unlock_result.store(false, Ordering::Release);
    let purged = Arc::new(AtomicU32::new(0));
    let purged_bg = purged.clone();
    let now = clock();
    let now_pw = now.clone();
    let pw = Arc::new(UnlockPassword::with_options(
        &home_path,
        Arc::new(move || *now_pw.lock().unwrap()),
        1024,
        1,
        1,
    ));
    pw.set("unlock-password-1").unwrap();
    let proc = CommandProcessor::new(br_core::CommandDeps {
        settings: settings2.clone(),
        store: Arc::new(|| None),
        keys: vault2.clone(),
        agent: agent.clone(),
        embedder: Arc::new(common::a3::FakeEmbedder::new()),
        thumbnailer: Arc::new(common::a3::FakeThumbs::new()),
        purge_all: Arc::new(move |_| {
            purged_bg.fetch_add(1, Ordering::AcqRel);
            3
        }),
        purge_all_undeleted: None,
        blobs: None,
        home: Some(home_path.clone()),
        password: Some(pw),
        ai_key: None,
        describer: None,
        redactor: None,
        chat_http: None,
        chat_providers: None,
    });
    let now_proc = now.clone();
    proc.set_now_for_test(move || *now_proc.lock().unwrap());
    let (now_mono, wall0, mono0) = (now.clone(), *now.lock().unwrap(), std::time::Instant::now());
    proc.set_monotonic_now_for_test(move || {
        mono0 + (*now_mono.lock().unwrap() - wall0).to_std().unwrap_or_default()
    });
    let mut ui = PortFixture::ui();
    let call = |s: &mut br_core::ClientSession, line: &str| {
        let r = proc.handle(s, line, &CancelToken::none());
        Envelope::parse(&r.line).unwrap()
    };

    for line in ["purge all", "purge all DELETE"] {
        let (ok, _, err) = call(&mut ui, line);
        assert!(!ok, "{line}");
        assert_eq!(
            CommandProcessor::ERR_UNLOCK_REQUIRED,
            err.unwrap(),
            "{line}"
        );
    }
    let (ok, _, err) = call(&mut ui, "unlock");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_HELLO_MISSING, err.unwrap());
    let (ok, _, err) = call(&mut ui, "purge all");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_PURGE_CONFIRM_DELETE, err.unwrap());
    let (ok, data, err) = call(&mut ui, "purge all DELETE");
    assert!(ok, "{err:?}");
    assert!(data.unwrap()["confirm"].is_string());
    assert_eq!(
        0,
        purged.load(Ordering::Acquire),
        "the token alone wipes nothing"
    );

    let (ok, _, err) = call(&mut ui, "purge all password wrong-password-1");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_WRONG_PASSWORD, err.unwrap());
    assert_eq!(0, purged.load(Ordering::Acquire));

    let (ok, data, err) = call(&mut ui, "purge all password unlock-password-1");
    assert!(ok, "{err:?}");
    let tok = data.unwrap()["confirm"].as_str().unwrap().to_string();
    let (ok, res, err) = call(&mut ui, &format!("purge confirm {tok}"));
    assert!(ok, "{err:?}");
    assert_eq!(3, res.unwrap()["purged"]);
    assert_eq!(1, purged.load(Ordering::Acquire));

    *now.lock().unwrap() += ChronoDuration::seconds(61);
    let (ok, _, err) = call(&mut ui, "purge all");
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_UNLOCK_REQUIRED, err.unwrap());

    for sep in ['\u{00A0}', '\u{3000}'] {
        let (ok, data, err) = call(&mut ui, &format!("purge all password{sep}unlock-password-1"));
        assert!(ok, "{err:?}");
        assert!(data.unwrap()["confirm"].is_string());
    }
}

#[test]
fn a_recovery_code_of_an_earlier_key_does_not_replace_the_key_of_the_data() {
    let _why = br_testwhy::why!("r-s21c-071 N3: an old recovery code that was still on the disk wrapped its old key over the key of the present history, which could not be opened from the next start on; the code is refused when it does not fit");
    let h = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let old = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(old.try_load_silent().unwrap());
    let code = old.create_recovery_code().unwrap();
    let kept = fs::read(DataPaths::recovery_key_file(h.path())).unwrap();
    fs::remove_file(DataPaths::key_file(h.path())).unwrap();
    fs::remove_file(DataPaths::recovery_key_file(h.path())).unwrap();

    let now = Arc::new(vault(&h, "dpapi", &tpm, SID_A, &c));
    assert!(now.try_load_silent().unwrap());
    let fp = fingerprint(&now);
    assert_ne!(fp, fingerprint(&old));
    fs::write(DataPaths::recovery_key_file(h.path()), &kept).unwrap();
    assert!(refused_as_earlier(&now, &code), "key loaded, no store yet");
    let store = open_store(&h, &now).unwrap();
    assert!(refused_as_earlier(&now, &code), "key loaded, store open");
    store.close();
    assert_eq!(fp, fingerprint(&now));

    let key_file = fs::read(DataPaths::key_file(h.path())).unwrap();
    fs::remove_file(DataPaths::key_file(h.path())).unwrap();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(refused_as_earlier(&v, &code), "no key loaded");
    assert!(!v.key_loaded());
    assert!(!DataPaths::key_file(h.path()).exists());

    fs::write(DataPaths::key_file(h.path()), key_file).unwrap();
    let v = Arc::new(vault(&h, "dpapi", &tpm, SID_A, &c));
    assert!(v.try_load_silent().unwrap());
    open_store(&h, &v).unwrap().close();
}

#[test]
fn a_recovery_code_still_brings_back_a_history_whose_key_is_gone() {
    let _why = br_testwhy::why!("r-s21c-071 N3: the check for codes of an earlier key must not refuse the case the code is made for: the wrapped key is lost or the data was moved to another PC, also with a store that is missing or damaged");
    for how in ["key file lost", "other account", "no store", "first page damaged", "overwritten", "store in use"] {
        let h = TempHome::new(None);
        let tpm = Arc::new(FakeTpm::default());
        let c = clock();
        let v = Arc::new(vault(&h, "dpapi", &tpm, SID_A, &c));
        assert!(v.try_load_silent().unwrap());
        let fp = fingerprint(&v);
        let code = v.create_recovery_code().unwrap();
        open_store(&h, &v).unwrap().close();
        let db = DataPaths::store_db(h.path());
        let mut data = fs::read(&db).unwrap();
        assert!(data.len() > 2 * 4096);
        match how {
            "no store" => fs::remove_file(&db).unwrap(),
            "first page damaged" => {
                data[100..2000].iter_mut().for_each(|b| *b ^= 0x55);
                fs::write(&db, &data).unwrap();
            }
            "overwritten" => fs::write(&db, vec![0u8; data.len()]).unwrap(),
            _ => {}
        }
        fs::remove_file(DataPaths::key_file(h.path())).unwrap();
        let sid = if how == "other account" { SID_B } else { SID_A };
        let back = Arc::new(vault(&h, "dpapi", &tpm, sid, &c));
        if how == "store in use" {
            let _held = hold(&db);
            assert!(matches!(back.unlock_with_recovery_code(&code), Err(CryptoError::Io(_))), "try again");
            assert!(!back.key_loaded());
            assert!(!DataPaths::key_file(h.path()).exists());
        }
        assert!(back.unlock_with_recovery_code(&code).unwrap(), "{how}");
        assert_eq!(fp, fingerprint(&back), "{how}");
        assert!(DataPaths::key_file(h.path()).exists(), "{how}");
        if ["key file lost", "other account"].contains(&how) {
            open_store(&h, &back).unwrap().close();
        }
    }
}

#[test]
fn an_earlier_code_never_reaches_a_passphrase_key_r2() {
    let _why = br_testwhy::why!("r-s21c-071 N3 with a passphrase (0.7.0 review R2): the locked screen now takes a recovery code, and the code of an earlier key was accepted: the wrong key sat in memory, and choosing Automatic as the page says wrote it over the key of the history");
    let old_home = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let old = vault(&old_home, "dpapi", &tpm, SID_A, &c);
    assert!(old.try_load_silent().unwrap());
    let code = old.create_recovery_code().unwrap();
    let kept = fs::read(DataPaths::recovery_key_file(old_home.path())).unwrap();

    let f = PortFixture::with_opts(common::ports::PortFixtureOpts {
        key_protection: "passphrase",
        load_silent: false,
        ..Default::default()
    });
    f.vault.set_tpm_provider_for_test(tpm.clone());
    assert!(f.vault.unlock_with_passphrase("my-long-passphrase"));
    open_store(&f.home, &f.vault).unwrap().close();
    let fp = fingerprint(&f.vault);
    let key_file = DataPaths::key_file(f.home.path());
    let before = fs::read(&key_file).unwrap();
    fs::write(DataPaths::recovery_key_file(f.home.path()), &kept).unwrap();

    let mut ui = PortFixture::ui();
    let line = format!("recovery unlock {}", serde_json::json!({ "code": code }));
    f.agent.unlocked.store(false, Ordering::Release);
    let (ok, _, err) = f.call(&mut ui, &line);
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_EARLIER_RECOVERY_CODE, err.unwrap());
    assert_eq!(fp, fingerprint(&f.vault), "the right key stays loaded");
    assert_eq!(before, fs::read(&key_file).unwrap());
    let next = reopened(&f);
    assert!(refused_as_earlier(&next, &code), "after a restart too");
    assert!(!next.key_loaded());
    assert!(next.unlock_with_passphrase("my-long-passphrase"));
}

fn refused_as_earlier(v: &KeyVault, code: &str) -> bool {
    matches!(v.unlock_with_recovery_code(code), Err(CryptoError::EarlierKey))
}

fn hold(path: &std::path::Path) -> fs::File {
    std::os::windows::fs::OpenOptionsExt::share_mode(fs::OpenOptions::new().read(true), 0).open(path).unwrap()
}

fn earlier_code(tpm: &Arc<FakeTpm>, c: &Arc<Mutex<DateTime<Utc>>>) -> (String, Vec<u8>) {
    let h = TempHome::new(None);
    let v = vault(&h, "dpapi", tpm, SID_A, c);
    assert!(v.try_load_silent().unwrap());
    let code = v.create_recovery_code().unwrap();
    (code, fs::read(DataPaths::recovery_key_file(h.path())).unwrap())
}

fn kept_keys(h: &TempHome) -> Vec<Vec<u8>> {
    fs::read_dir(DataPaths::key_file(h.path()).parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("datakey.bin.kept-"))
        .map(|e| fs::read(e.path()).unwrap())
        .collect()
}

#[test]
fn an_unchecked_code_never_costs_a_good_key_file_r1() {
    let _why = br_testwhy::why!("fix070-recovery review R1: with no key loaded, a store that could not be read or was missing let the code of an earlier key overwrite a good key file; a store in use asks to try again, and without a store the key file is kept as a copy that Delete everything removes");
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let (code, record) = earlier_code(&tpm, &c);
    let h = TempHome::new(None);
    let good = Arc::new(vault(&h, "dpapi", &tpm, SID_A, &c));
    assert!(good.try_load_silent().unwrap());
    open_store(&h, &good).unwrap().close();
    let fp = fingerprint(&good);
    let key_file = DataPaths::key_file(h.path());
    let db = DataPaths::store_db(h.path());
    let before = fs::read(&key_file).unwrap();
    fs::write(DataPaths::recovery_key_file(h.path()), &record).unwrap();

    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    let held = hold(&db);
    assert!(matches!(v.unlock_with_recovery_code(&code), Err(CryptoError::Io(_))));
    drop(held);
    assert!(!v.key_loaded());
    assert_eq!(before, fs::read(&key_file).unwrap());
    assert!(kept_keys(&h).is_empty());

    let away = db.with_extension("away");
    fs::rename(&db, &away).unwrap();
    assert!(v.unlock_with_recovery_code(&code).unwrap());
    assert_eq!(vec![before.clone()], kept_keys(&h));
    fs::rename(&away, &db).unwrap();
    fs::write(&key_file, &before).unwrap();
    let back = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(back.try_load_silent().unwrap());
    assert_eq!(fp, fingerprint(&back), "the kept copy opens the history");

    back.destroy_key().unwrap();
    assert!(kept_keys(&h).is_empty());
}

#[test]
fn a_kept_key_file_goes_with_the_next_protection_change_w1() {
    let _why = br_testwhy::why!("fix071-recovery review W1: a kept key file outlived later changes of the protection, so an old passphrase or an old Windows wrap still opened the key; it goes when the store is here and the present key opens it, and stays while it may be the only key of a missing store");
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let h = TempHome::new(None);
    let v = Arc::new(vault(&h, "passphrase", &tpm, SID_A, &c));
    assert!(v.unlock_with_passphrase("my-long-passphrase"));
    let code = v.create_recovery_code().unwrap();
    open_store(&h, &v).unwrap().close();
    let db = DataPaths::store_db(h.path());
    let away = db.with_extension("away");
    fs::rename(&db, &away).unwrap();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(v.unlock_with_recovery_code(&code).unwrap());
    assert_eq!(1, kept_keys(&h).len(), "a passphrase cannot be tried without asking");
    fs::rename(&away, &db).unwrap();
    v.migrate_approved();
    assert_eq!(KeyVault::MODE_DPAPI, v.protection());
    assert!(kept_keys(&h).is_empty(), "the old passphrase opens nothing any more");

    fs::rename(&db, &away).unwrap();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(v.unlock_with_recovery_code(&code).unwrap());
    assert!(kept_keys(&h).is_empty(), "no copy of a file with the same key");

    let (code, record) = earlier_code(&tpm, &c);
    let good = fs::read(DataPaths::key_file(h.path())).unwrap();
    fs::write(DataPaths::recovery_key_file(h.path()), &record).unwrap();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(v.unlock_with_recovery_code(&code).unwrap());
    v.rewrap_to_passphrase("another-passphrase").unwrap();
    assert_eq!(vec![good.clone()], kept_keys(&h), "the store is missing");
    fs::rename(&away, &db).unwrap();
    v.migrate_approved();
    assert_eq!(KeyVault::MODE_DPAPI, v.protection());
    assert_eq!(vec![good], kept_keys(&h), "the present key does not open the store");
}

#[test]
fn a_kept_key_file_left_by_a_protection_change_goes_when_the_store_opens_z2() {
    let _why = br_testwhy::why!("fix071-recovery review Z2: a kept key file that was in use during a protection change stayed until the next change, so the old passphrase still opened the key; it goes when the store opens, but only when the protection changed after the copy");
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let h = TempHome::new(None);
    let v = Arc::new(vault(&h, "passphrase", &tpm, SID_A, &c));
    assert!(v.unlock_with_passphrase("my-long-passphrase"));
    let code = v.create_recovery_code().unwrap();
    open_store(&h, &v).unwrap().close();
    let db = DataPaths::store_db(h.path());
    let away = db.with_extension("away");
    fs::rename(&db, &away).unwrap();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(v.unlock_with_recovery_code(&code).unwrap());
    fs::rename(&away, &db).unwrap();
    v.store_opened();
    assert_eq!(1, kept_keys(&h).len(), "the protection did not change yet");

    let kept = fs::read_dir(DataPaths::key_file(h.path()).parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().contains(".kept-"))
        .unwrap();
    let held = hold(&kept);
    v.migrate_approved();
    drop(held);
    assert_eq!(KeyVault::MODE_DPAPI, v.protection());
    assert_eq!(1, kept_keys(&h).len());

    let next = vault(&h, "dpapi", &tpm, SID_A, &c);
    assert!(next.try_load_silent().unwrap());
    fs::rename(&db, &away).unwrap();
    next.store_opened();
    assert_eq!(1, kept_keys(&h).len(), "the store is missing");
    fs::rename(&away, &db).unwrap();
    next.store_opened();
    assert!(kept_keys(&h).is_empty());

    let (code, record) = earlier_code(&tpm, &c);
    fs::write(DataPaths::recovery_key_file(h.path()), &record).unwrap();
    fs::remove_file(&db).unwrap();
    let v = Arc::new(vault(&h, "dpapi", &tpm, SID_A, &c));
    assert!(v.unlock_with_recovery_code(&code).unwrap());
    open_store(&h, &v).unwrap().close();
    v.store_opened();
    assert_eq!(1, kept_keys(&h).len(), "the rewrite by the recovery itself is no change of the protection");
}

#[test]
fn the_tpm_key_of_a_kept_key_file_stays_w1() {
    let _why = br_testwhy::why!("fix071-recovery review W1: a kept file with a TPM wrap is worth nothing when a later change of the protection deletes the TPM key it needs");
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let (code, record) = earlier_code(&tpm, &c);
    let h = TempHome::new(None);
    let v = vault(&h, "tpm", &tpm, SID_A, &c);
    assert!(v.try_load_silent().unwrap());
    fs::write(DataPaths::recovery_key_file(h.path()), &record).unwrap();
    let v = vault(&h, "tpm", &tpm, SID_A, &c);
    assert!(v.unlock_with_recovery_code(&code).unwrap());
    v.rewrap_to_passphrase("another-passphrase").unwrap();
    assert_eq!(1, kept_keys(&h).len());
    assert!(tpm.deleted.lock().unwrap().is_empty());
    v.destroy_key().unwrap();
    assert!(kept_keys(&h).is_empty());
    assert_eq!(1, tpm.deleted.lock().unwrap().len());
}

#[test]
fn a_new_data_key_never_meets_a_kept_key_file_w2() {
    let _why = br_testwhy::why!("fix071-recovery review W2, W4: a kept file of an earlier key stayed next to a new data key, and a read-only recovery file could never be deleted, so no key was made; both go first");
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let (_, record) = earlier_code(&tpm, &c);
    let h = TempHome::new(None);
    let key_file = DataPaths::key_file(h.path());
    let recovery = DataPaths::recovery_key_file(h.path());
    let kept = key_file.with_file_name("datakey.bin.kept-1");
    fs::create_dir_all(key_file.parent().unwrap()).unwrap();
    fs::write(&recovery, &record).unwrap();
    let mut access = fs::metadata(&recovery).unwrap().permissions();
    access.set_readonly(true);
    fs::set_permissions(&recovery, access).unwrap();
    fs::write(&kept, b"old").unwrap();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    let held = hold(&kept);
    assert!(v.try_load_silent().is_err());
    assert!(!key_file.exists());
    drop(held);
    assert!(v.try_load_silent().unwrap());
    assert!(!kept.exists() && !recovery.exists());
}

#[test]
fn a_key_file_that_cannot_be_copied_is_not_replaced_w3() {
    let _why = br_testwhy::why!("fix071-recovery review W3: when the key file could not be copied the recovery code was refused; the key is loaded and the file stays as it is until a copy works");
    struct LetGo(Arc<Mutex<Option<fs::File>>>);
    impl DpapiProvider for LetGo {
        fn protect(&self, data: &[u8], description: &str) -> Result<Vec<u8>, u32> {
            self.0.lock().unwrap().take();
            br_core::crypto::Win32DpapiProvider.protect(data, description)
        }
        fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, u32> {
            br_core::crypto::Win32DpapiProvider.unprotect(blob)
        }
    }
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let (code, record) = earlier_code(&tpm, &c);
    let h = TempHome::new(None);
    assert!(vault(&h, "dpapi", &tpm, SID_A, &c).try_load_silent().unwrap());
    let key_file = DataPaths::key_file(h.path());
    let good = fs::read(&key_file).unwrap();
    fs::write(DataPaths::recovery_key_file(h.path()), &record).unwrap();
    let v = vault(&h, "dpapi", &tpm, SID_A, &c);
    let held = Arc::new(Mutex::new(Some(hold(&key_file))));
    v.set_dpapi_provider_for_test(Arc::new(LetGo(held.clone())));
    assert!(v.unlock_with_recovery_code(&code).unwrap());
    assert!(v.rewrap_to_passphrase("another-passphrase").is_err());
    drop(held.lock().unwrap().take());
    assert!(v.key_loaded());
    assert_eq!(good, fs::read(&key_file).unwrap());
    assert!(kept_keys(&h).is_empty());
    v.rewrap_to_passphrase("another-passphrase").unwrap();
    assert_eq!(vec![good], kept_keys(&h));
}

#[test]
fn a_key_file_in_use_is_not_a_wrong_passphrase_w4() {
    let _why = br_testwhy::why!("fix071-recovery review W4: while another program held the key file the right passphrase was called wrong");
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts {
        key_protection: "passphrase",
        load_silent: false,
        ..Default::default()
    });
    assert!(f.vault.unlock_with_passphrase("my-long-passphrase"));
    f.agent.unlocked.store(false, Ordering::Release);
    let mut ui = PortFixture::ui();
    let held = hold(&DataPaths::key_file(f.home.path()));
    assert_eq!(CommandProcessor::ERR_RECOVERY_BUSY, f.call(&mut ui, "unlock my-long-passphrase").2.unwrap());
    drop(held);
    assert!(f.call(&mut ui, "unlock my-long-passphrase").0);
    assert_eq!(CommandProcessor::ERR_WRONG_PASSPHRASE, f.call(&mut ui, "unlock my-wrong-passphrase").2.unwrap());
}

#[test]
fn an_earlier_code_does_not_reset_the_unlock_password_r2() {
    let _why = br_testwhy::why!("fix070-recovery review R2: a password reset took the code of an earlier data key; it is checked against the data like the recovery unlock");
    let (code, record) = earlier_code(&Arc::new(FakeTpm::default()), &clock());
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts { hello_available: false, ..Default::default() });
    f.password.set("first-password").unwrap();
    let mine = f.vault.create_recovery_code().unwrap();
    let record_file = DataPaths::recovery_key_file(f.home.path());
    let my_record = fs::read(&record_file).unwrap();
    let mut ui = PortFixture::ui();
    let reset = |code: &str| format!("password reset {}", serde_json::json!({ "code": code, "new": "second-password" }));

    fs::write(&record_file, &record).unwrap();
    let (ok, _, err) = f.call(&mut ui, &reset(&code));
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_EARLIER_RECOVERY_CODE, err.unwrap());
    assert!(matches!(f.password.verify(Some("first-password")), br_core::crypto::PasswordCheck::Ok));

    fs::write(&record_file, &my_record).unwrap();
    let (ok, _, err) = f.call(&mut ui, &reset(&mine));
    assert!(ok, "{err:?}");
    assert!(matches!(f.password.verify(Some("second-password")), br_core::crypto::PasswordCheck::Ok));
}

#[test]
fn a_new_data_key_never_meets_an_earlier_recovery_file_r3() {
    let _why = br_testwhy::why!("fix070-recovery review R3: a recovery file that could not be deleted was ignored and stayed next to the next data key; Delete everything reports it, and no new key is made before it is gone");
    let tpm = Arc::new(FakeTpm::default());
    let c = clock();
    let (_, record) = earlier_code(&tpm, &c);
    for mode in ["dpapi", "passphrase"] {
        let h = TempHome::new(None);
        let key_file = DataPaths::key_file(h.path());
        let recovery = DataPaths::recovery_key_file(h.path());
        fs::create_dir_all(recovery.parent().unwrap()).unwrap();
        fs::write(&recovery, &record).unwrap();
        let v = vault(&h, mode, &tpm, SID_A, &c);
        let load = |v: &KeyVault| match mode {
            "dpapi" => v.try_load_silent().unwrap_or(false),
            _ => v.unlock_with_passphrase("my-long-passphrase"),
        };
        let held = hold(&recovery);
        assert!(!load(&v), "{mode}");
        assert!(!key_file.exists(), "{mode}");
        drop(held);
        assert!(load(&v), "{mode}");
        assert!(!recovery.exists(), "{mode}");

        v.create_recovery_code().unwrap();
        let held = hold(&recovery);
        assert!(matches!(v.destroy_key(), Err(CryptoError::Io(_))), "{mode}");
        assert!(!v.has_recovery_code().unwrap(), "{mode}");
        assert!(!load(&v), "{mode}");
        assert!(!key_file.exists(), "{mode}");
        drop(held);
        assert!(load(&v), "{mode}");
        assert!(!recovery.exists(), "{mode}");
    }
}

#[test]
fn a_recovery_file_in_use_is_not_a_missing_code() {
    let _why = br_testwhy::why!("fix070-recovery review: while another program held recovery.bin the agent said that no recovery code is set; it says to try again");
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts::default());
    let code = f.vault.create_recovery_code().unwrap();
    let mut ui = PortFixture::ui();
    let unlock = format!("recovery unlock {}", serde_json::json!({ "code": code }));
    let held = hold(&DataPaths::recovery_key_file(f.home.path()));
    for line in ["recovery", &unlock] {
        assert_eq!(CommandProcessor::ERR_RECOVERY_BUSY, f.call(&mut ui, line).2.unwrap(), "{line}");
    }
    drop(held);
    assert_eq!(Some(true), f.call(&mut ui, "recovery").1.unwrap()["set"].as_bool());
}

fn open_store(h: &TempHome, v: &Arc<KeyVault>) -> Result<br_core::EncryptedStore, br_core::StoreError> {
    let v = v.clone();
    br_core::EncryptedStore::open(h.path(), move || v.derive("betterrecall-sqlite").unwrap().to_vec(), None)
}

fn reopened(f: &PortFixture) -> KeyVault {
    let s = f.settings.clone();
    KeyVault::new(f.home.path(), move || s.current(), None, false)
}

#[test]
fn passphrase_can_be_set_without_hello_g6() {
    let _why = br_testwhy::why!("G6: without Windows Hello a passphrase could never be set, Save asked for a Hello unlock first; passphrase rescue sets it after the presence check, and the password, the passphrase and the recovery code all keep working");
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts { hello_available: false, ..Default::default() });
    let mut ui = PortFixture::ui();
    f.password.set("unlock-pw-1").unwrap();
    f.set_settings(serde_json::json!({"security": {"unlockMethod": "password"}}));
    f.agent.unlock_result.store(false, Ordering::Release);
    let code = f.vault.create_recovery_code().unwrap();
    let fp = fingerprint(&f.vault);
    let key_file = DataPaths::key_file(f.home.path());
    let before = fs::read(&key_file).unwrap();
    let save = r#"settings set {"security":{"keyProtection":"passphrase"}}"#;
    let set = r#"passphrase rescue {"passphrase":"my-long-passphrase"}"#;

    let (ok, _, err) = f.call(&mut ui, save);
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_PASSPHRASE_FIRST, err.unwrap());
    let (ok, _, err) = f.call(&mut ui, set);
    assert!(!ok, "no presence check yet");
    assert_eq!(CommandProcessor::ERR_PRESENCE_REQUIRED, err.unwrap());
    assert!(!f.call(&mut ui, "confirm-presence wrong-pw").0);
    assert!(!f.call(&mut ui, set).0, "a wrong password confirms nothing");
    assert_eq!(before, fs::read(&key_file).unwrap());

    assert!(f.call(&mut ui, "confirm-presence unlock-pw-1").0);
    let blocked = key_file.with_file_name(format!("{}.tmp", key_file.file_name().unwrap().to_string_lossy()));
    fs::create_dir(&blocked).unwrap();
    assert!(!f.call(&mut ui, set).0, "the new file cannot be written");
    assert_eq!(before, fs::read(&key_file).unwrap(), "the old protection stays");
    assert_eq!("dpapi", f.current_settings().security.key_protection);
    assert!(reopened(&f).try_load_silent().unwrap());
    fs::remove_dir(&blocked).unwrap();

    let (ok, _, err) = f.call(&mut ui, set);
    assert!(ok, "{err:?}");
    assert_eq!(KeyVault::MODE_PASSPHRASE, f.vault.protection());
    assert_eq!("passphrase", f.current_settings().security.key_protection);
    assert_eq!("password", f.current_settings().security.unlock_method);
    assert!(f.call(&mut ui, save).0, "Save goes through afterwards");

    f.agent.unlocked.store(false, Ordering::Release);
    assert!(!f.call(&mut ui, "unlock my-long-passphrase").0, "the unlock password stays the unlock password");
    assert!(f.call(&mut ui, "unlock unlock-pw-1").0);

    let next = reopened(&f);
    assert!(next.needs_passphrase());
    assert!(!next.unlock_with_passphrase("unlock-pw-1"));
    assert!(next.unlock_with_passphrase("my-long-passphrase"));
    assert_eq!(fp, fingerprint(&next));
    let rescued = reopened(&f);
    assert!(rescued.unlock_with_recovery_code(&code).unwrap());
    assert_eq!(fp, fingerprint(&rescued));
}

#[test]
fn passphrase_can_be_set_without_hello_and_password_g6() {
    let _why = br_testwhy::why!("G6: with neither Windows Hello nor an unlock password the passphrase set in the app is also what unlocks, so nobody is shut out");
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts { hello_available: false, ..Default::default() });
    let mut ui = PortFixture::ui();
    f.agent.unlock_result.store(false, Ordering::Release);
    *f.agent.unlock_detailed_result.lock().unwrap() = Some(br_core::HelloVerifyResult::DeviceNotPresent);
    assert!(f.call(&mut ui, "confirm-presence").0);
    let (ok, _, err) = f.call(&mut ui, r#"passphrase rescue {"passphrase":"my-long-passphrase"}"#);
    assert!(ok, "{err:?}");
    assert!(f.call(&mut ui, r#"settings set {"security":{"keyProtection":"passphrase"}}"#).0);
    f.agent.unlocked.store(false, Ordering::Release);
    assert!(!f.call(&mut ui, "unlock wrong-passphrase").0);
    let (ok, _, err) = f.call(&mut ui, "unlock my-long-passphrase");
    assert!(ok, "{err:?}");
}

#[test]
fn a_key_the_tpm_is_losing_can_be_saved_without_hello_g6() {
    let _why = br_testwhy::why!("G6: passphrase rescue needs the presence check now, but a cleared TPM can break Windows Hello too; a key at risk must still be saved");
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts { key_protection: "tpm", ..Default::default() });
    let tpm = Arc::new(FakeTpm::default());
    f.vault.set_tpm_provider_for_test(tpm.clone());
    assert!(f.vault.try_load_silent().unwrap());
    let mut ui = PortFixture::ui();
    let set = r#"passphrase rescue {"passphrase":"my-long-passphrase"}"#;
    assert_eq!(CommandProcessor::ERR_PRESENCE_REQUIRED, f.call(&mut ui, set).2.unwrap());
    tpm.fail(win32::NTE_BAD_KEYSET, u32::MAX);
    assert!(!f.vault.check_tpm_health());
    assert!(f.call(&mut ui, set).0);
    assert_eq!(KeyVault::MODE_PASSPHRASE, f.vault.protection());
}

#[test]
fn only_the_tpm_can_skip_the_presence_check_k1() {
    let _why = br_testwhy::why!("K1: renaming, blocking or changing datakey.bin also raised the key-at-risk flag and so skipped the presence check of passphrase rescue; only a permanent refusal by the TPM of our own file does now");
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts { key_protection: "tpm", ..Default::default() });
    let tpm = Arc::new(FakeTpm::default());
    f.vault.set_tpm_provider_for_test(tpm.clone());
    f.vault.set_keylost_retry_delay_for_test(Duration::ZERO);
    assert!(f.vault.try_load_silent().unwrap());
    let mut ui = PortFixture::ui();
    let key_file = DataPaths::key_file(f.home.path());
    let own = fs::read(&key_file).unwrap();
    let mut refused = |what: &str| {
        assert!(!f.vault.check_tpm_health(), "{what}");
        assert!(f.vault.tpm_key_at_risk(), "{what}: the warning stays");
        let err = f.call(&mut ui, r#"passphrase rescue {"passphrase":"my-long-passphrase"}"#).2;
        assert_eq!(Some(CommandProcessor::ERR_PRESENCE_REQUIRED.to_string()), err, "{what}");
        assert_eq!(KeyVault::MODE_TPM, f.vault.protection());
    };

    fs::remove_file(&key_file).unwrap();
    refused("missing file");
    let mut other = own.clone();
    *other.last_mut().unwrap() ^= 1;
    fs::write(&key_file, &other).unwrap();
    refused("changed file");
    tpm.fail(win32::NTE_BAD_KEYSET, u32::MAX);
    refused("changed file the TPM refuses");
    fs::write(&key_file, &own).unwrap();
    tpm.fail(win32::TPM_E_RETRY, u32::MAX);
    refused("busy TPM");
    tpm.fail(win32::NTE_BAD_KEYSET, u32::MAX);
    assert!(!f.vault.check_tpm_health());
    assert!(f.vault.tpm_key_lost());
    fs::remove_file(&key_file).unwrap();
    refused("missing file after a real loss");
}

#[test]
fn rescue_never_replaces_a_passphrase_k2() {
    let _why = br_testwhy::why!("K2: passphrase rescue replaced an existing passphrase without the old one and so got around D-9; it sets the first passphrase only");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();
    assert!(f.call(&mut ui, "confirm-presence").0);
    assert!(f.call(&mut ui, r#"passphrase rescue {"passphrase":"first-passphrase"}"#).0);
    let before = fs::read(DataPaths::key_file(f.home.path())).unwrap();
    let (ok, _, err) = f.call(&mut ui, r#"passphrase rescue {"passphrase":"second-passphrase"}"#);
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_PASSPHRASE_NEEDED, err.unwrap());
    assert!(f.vault.rewrap_to_passphrase("second-passphrase").is_err());
    assert_eq!(before, fs::read(DataPaths::key_file(f.home.path())).unwrap());
    assert!(f.vault.unlock_with_passphrase("first-passphrase"));
}

#[test]
fn a_recovered_key_the_tpm_lost_can_be_saved_l1() {
    let _why = br_testwhy::why!("L1: after a recovery code unlock whose new TPM file could not be written, the old file was not known as ours, so the rescue asked for a check a user without Hello may not pass; a whole file of this account and folder counts now");
    for (case, ours) in [("own file", true), ("other account", false), ("other folder", false), ("damaged", false), ("missing", false)] {
        let h = TempHome::new(None);
        let tpm = Arc::new(FakeTpm::default());
        let c = clock();
        let v = vault(&h, "tpm", &tpm, SID_A, &c);
        assert!(v.try_load_silent().unwrap());
        let code = v.create_recovery_code().unwrap();
        let key_file = DataPaths::key_file(h.path());
        let mut bytes = fs::read(&key_file).unwrap();
        match case {
            "other folder" => bytes[7] ^= 1,
            "damaged" => bytes.truncate(bytes.len() - 1),
            _ => {}
        }
        fs::write(&key_file, &bytes).unwrap();
        tpm.fail(win32::NTE_BAD_KEYSET, u32::MAX);
        let back = vault(&h, "tpm", &tpm, if case == "other account" { SID_B } else { SID_A }, &c);
        if case == "missing" {
            fs::remove_file(&key_file).unwrap();
        }
        let blocked = key_file.with_file_name(format!("{}.tmp", key_file.file_name().unwrap().to_string_lossy()));
        fs::create_dir(&blocked).unwrap();
        assert!(back.unlock_with_recovery_code(&code).unwrap(), "{case}");
        if case == "missing" {
            fs::write(&key_file, &bytes).unwrap();
        }
        let _ = back.check_tpm_health();
        assert_eq!(ours, back.tpm_key_lost(), "{case}");
    }
}

#[test]
fn a_lost_tpm_key_still_asks_for_the_unlock_password_l2() {
    let _why = br_testwhy::why!("L2: the Windows user can delete a named TPM key and then set a passphrase without any check; when an unlock password exists it is asked for, without one the key can still be saved");
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts { key_protection: "tpm", ..Default::default() });
    let tpm = Arc::new(FakeTpm::default());
    f.vault.set_tpm_provider_for_test(tpm.clone());
    f.vault.set_keylost_retry_delay_for_test(Duration::ZERO);
    assert!(f.vault.try_load_silent().unwrap());
    f.password.set("unlock-pw-1").unwrap();
    f.agent.unlock_result.store(false, Ordering::Release);
    tpm.fail(win32::NTE_BAD_KEYSET, u32::MAX);
    assert!(!f.vault.check_tpm_health());
    assert!(f.vault.tpm_key_lost());
    let mut ui = PortFixture::ui();
    let set = r#"passphrase rescue {"passphrase":"my-long-passphrase"}"#;
    assert_eq!(CommandProcessor::ERR_PRESENCE_REQUIRED, f.call(&mut ui, set).2.unwrap());
    assert!(!f.call(&mut ui, "confirm-presence").0, "Hello is broken too");
    assert!(f.call(&mut ui, "confirm-presence unlock-pw-1").0, "the password works although Hello is the unlock method");
    assert!(f.call(&mut ui, set).0);
    assert_eq!(KeyVault::MODE_PASSPHRASE, f.vault.protection());
}

#[test]
fn a_forgotten_passphrase_is_replaced_with_the_recovery_code_r1() {
    let _why = br_testwhy::why!("Optiplex 0.7.0 find 2: the locked screen offered no way to type the recovery code when a passphrase protects the key; this is the path it now uses: status and unlock work while the key is locked, wrong codes are limited, and the forgotten passphrase can be replaced");
    let f = PortFixture::with_opts(common::ports::PortFixtureOpts {
        key_protection: "passphrase",
        load_silent: false,
        store_open: false,
        ..Default::default()
    });
    assert!(f.vault.unlock_with_passphrase("forgotten-passphrase"));
    let code = f.vault.create_recovery_code().unwrap();
    let fp = fingerprint(&f.vault);
    let home = f.home.path().to_path_buf();
    let open = |v: &Arc<KeyVault>| {
        let v = v.clone();
        br_core::EncryptedStore::open(&home, move || v.derive("betterrecall-sqlite").unwrap().to_vec(), None).unwrap()
    };
    let first = open(&f.vault);
    first.set_meta("r1", Some("history")).unwrap();
    first.close();
    drop(first);

    let settings = Arc::new(br_core::SettingsStore::load(&home));
    let s = settings.clone();
    let vault = Arc::new(KeyVault::new(&home, move || s.current(), None, false));
    vault.set_tpm_provider_for_test(Arc::new(FakeTpm::default()));
    vault.set_hello_available_for_test(true);
    let now = clock();
    let n = now.clone();
    vault.set_now_for_test(move || *n.lock().unwrap());
    assert!(!vault.try_load_silent().unwrap());
    let agent = Arc::new(common::a3::FakeAgent::new());
    agent.unlocked.store(false, Ordering::Release);
    let store: Arc<Mutex<Option<Arc<br_core::EncryptedStore>>>> = Arc::default();
    let st = store.clone();
    let proc = CommandProcessor::new(br_core::CommandDeps {
        settings: settings.clone(),
        store: Arc::new(move || st.lock().unwrap().clone()),
        keys: vault.clone(),
        agent: agent.clone(),
        embedder: Arc::new(common::a3::FakeEmbedder::new()),
        thumbnailer: Arc::new(common::a3::FakeThumbs::new()),
        purge_all: Arc::new(|_| 0),
        purge_all_undeleted: None,
        blobs: None,
        home: Some(home.clone()),
        password: None,
        ai_key: None,
        describer: None,
        redactor: None,
        chat_http: None,
        chat_providers: None,
    });
    let mut ui = PortFixture::ui();
    let mut call = |line: &str| {
        let r = proc.handle(&mut ui, line, &CancelToken::none());
        Envelope::parse(&r.line).unwrap()
    };
    let unlock = format!("recovery unlock {}", serde_json::json!({ "code": code }));

    assert_eq!(Some(true), call("recovery").1.unwrap()["set"].as_bool(), "known while the key is locked");
    let wrong = r#"recovery unlock {"code":"AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA"}"#;
    assert_eq!(CommandProcessor::ERR_WRONG_RECOVERY_CODE, call(wrong).2.unwrap());
    let limited = (0..10).any(|_| call(wrong).2.unwrap() != CommandProcessor::ERR_WRONG_RECOVERY_CODE);
    assert!(limited, "wrong codes are limited");
    assert!(!call(&unlock).0, "the right code waits too");
    assert!(!vault.key_loaded());
    *now.lock().unwrap() += ChronoDuration::hours(24);

    let (ok, _, err) = call(&unlock);
    assert!(ok, "{err:?}");
    assert_eq!(fp, fingerprint(&vault));
    assert_eq!(1, agent.key_recovered_calls.load(Ordering::SeqCst), "the agent is told to open the store");
    let opened = open(&vault);
    assert_eq!(Some("history".to_string()), opened.get_meta("r1").unwrap(), "the old history is readable");
    *store.lock().unwrap() = Some(Arc::new(opened));
    assert_eq!(KeyVault::MODE_PASSPHRASE, vault.protection(), "nothing weaker without the user");

    agent.unlocked.store(false, Ordering::Release);
    assert!(call(&unlock).0, "also after a lock, with the key still loaded");
    agent.unlocked.store(true, Ordering::Release);

    let (ok, _, err) = call(r#"settings set {"security":{"keyProtection":"auto"}}"#);
    assert!(ok, "Automatic needs no old passphrase after the code: {err:?}");
    let t = std::time::Instant::now();
    while vault.protection() == KeyVault::MODE_PASSPHRASE {
        assert!(t.elapsed() < Duration::from_secs(10), "the forgotten passphrase is still in place");
        std::thread::sleep(Duration::from_millis(20));
    }
    let (ok, _, err) = call(r#"passphrase rescue {"passphrase":"new-passphrase-1"}"#);
    assert!(ok, "a new passphrase: {err:?}");
    let s = settings.clone();
    let next = KeyVault::new(&home, move || s.current(), None, false);
    assert!(!next.unlock_with_passphrase("forgotten-passphrase"));
    assert!(next.unlock_with_passphrase("new-passphrase-1"));
    assert_eq!(fp, fingerprint(&next));
}
