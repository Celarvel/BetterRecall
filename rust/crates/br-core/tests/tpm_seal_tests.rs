// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5: data key sealed in the TPM (key file mode byte 4) instead of the RSA-2048 wrap
//! (mode byte 1): new keys, migration of RSA files, verify-before-write, unseal errors.

mod common;

use std::collections::HashSet;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use br_contracts::Settings;
use br_core::crypto::{CryptoError, DpapiProvider, KeyVault, TpmProvider};
use common::TempHome;

#[derive(Default)]
struct FakeTpm {
    keys: Mutex<HashSet<String>>,
    deleted: Mutex<Vec<String>>,
    can_seal: AtomicBool,
    corrupt_unseal: AtomicBool,
    unseal_fail: Mutex<Option<i32>>,
    ensure_calls: AtomicU32,
    seals: AtomicU32,
}

const MARK: &[u8] = b"SEALED";

impl TpmProvider for FakeTpm {
    fn provider_available(&self) -> bool {
        true
    }
    fn ensure_key(&self, name: &str) -> Result<(), i32> {
        self.ensure_calls.fetch_add(1, Ordering::SeqCst);
        self.keys.lock().unwrap().insert(name.to_string());
        Ok(())
    }
    fn encrypt(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>, i32> {
        self.keys.lock().unwrap().insert(name.to_string());
        Ok(plain.iter().map(|b| b ^ 0x5A).collect())
    }
    fn decrypt(&self, _name: &str, wrapped: &[u8]) -> Result<Vec<u8>, i32> {
        Ok(wrapped.iter().map(|b| b ^ 0x5A).collect())
    }
    fn delete_key(&self, name: &str) -> Result<(), i32> {
        self.keys.lock().unwrap().remove(name);
        self.deleted.lock().unwrap().push(name.to_string());
        Ok(())
    }
    fn seal_available(&self) -> bool {
        self.can_seal.load(Ordering::SeqCst)
    }
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, i32> {
        self.seals.fetch_add(1, Ordering::SeqCst);
        Ok(sealed_blob(plain))
    }
    fn unseal(&self, blob: &[u8]) -> Result<Vec<u8>, i32> {
        if let Some(hr) = *self.unseal_fail.lock().unwrap() {
            return Err(hr);
        }
        let data = &blob[blob.len() - 32..];
        let mut k: Vec<u8> = data.iter().map(|b| b ^ 0x33).collect();
        if self.corrupt_unseal.load(Ordering::SeqCst) {
            k[0] ^= 1;
        }
        Ok(k)
    }
}

fn sealed_blob(plain: &[u8]) -> Vec<u8> {
    let mut private = MARK.to_vec();
    private.extend_from_slice(&[0u8; 8]);
    let mut public = vec![0x00, 0x08, 0x00, 0x0B];
    public.extend_from_slice(&br_core::crypto::tpm_seal::SEALED_ATTRIBUTES.to_be_bytes());
    public.extend_from_slice(&[0, 0, 0, 0x10, 0, 32]);
    public.extend(plain.iter().map(|b| b ^ 0x33));
    let mut blob = (private.len() as u16).to_be_bytes().to_vec();
    blob.extend_from_slice(&private);
    blob.extend_from_slice(&(public.len() as u16).to_be_bytes());
    blob.extend_from_slice(&public);
    blob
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

fn vault(home: &TempHome, tpm: &Arc<FakeTpm>) -> KeyVault {
    let mut s = Settings::default();
    s.security.key_protection = "tpm".to_string();
    let v = KeyVault::new(home.path(), move || s.clone(), None, false);
    v.set_tpm_provider_for_test(tpm.clone());
    v.set_dpapi_provider_for_test(Arc::new(FakeDpapi));
    v.set_sid_provider_for_test(|| Some("S-1-5-21-1-1-1-1001".to_string()));
    v.set_keylost_retry_delay_for_test(Duration::ZERO);
    v
}

fn key_file(home: &TempHome) -> Vec<u8> {
    fs::read(home.path().join("keys").join("datakey.bin")).unwrap()
}

#[test]
fn new_key_is_sealed_without_creating_an_rsa_key() {
    let _why = br_testwhy::why!("72e7fcc: TPM mode seals new data keys under SRK as mode byte 4 without creating an RSA key (agents.md 3.4)");
    let home = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    tpm.can_seal.store(true, Ordering::SeqCst);
    let v = vault(&home, &tpm);
    assert!(v.try_load_silent().unwrap());
    assert_eq!("tpm", v.protection());
    let file = key_file(&home);
    assert_eq!(b"BRK1", &file[..4]);
    assert_eq!(4, file[4], "mode byte 4 = sealed");
    assert_eq!(0, tpm.ensure_calls.load(Ordering::SeqCst), "no RSA key created");
    assert!(tpm.keys.lock().unwrap().is_empty());
    assert_eq!(None, KeyVault::tpm_name_in_file(&file), "nothing for uninstall to delete");
    let tag = v.derive("t").unwrap();

    let v2 = vault(&home, &tpm);
    assert!(v2.try_load_silent().unwrap());
    assert_eq!(tag, v2.derive("t").unwrap(), "same key after reload");
    assert!(v2.check_tpm_health());
}

#[test]
fn rsa_key_file_is_resealed_and_its_rsa_key_deleted() {
    let _why = br_testwhy::why!("72e7fcc: legacy RSA mode-1 key files reseal to TPM mode 4 on unlock and delete old RSA key after verified write (agents.md 3.4)");
    let home = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    let v = vault(&home, &tpm);
    assert!(v.try_load_silent().unwrap());
    assert_eq!(1, key_file(&home)[4], "no sealing: RSA wrap as before 0.4.5");
    assert_eq!(1, tpm.keys.lock().unwrap().len());
    let tag = v.derive("t").unwrap();
    drop(v);

    tpm.can_seal.store(true, Ordering::SeqCst);
    let v2 = vault(&home, &tpm);
    assert!(v2.try_load_silent().unwrap());
    assert_eq!(tag, v2.derive("t").unwrap());
    assert_eq!(4, key_file(&home)[4], "resealed at load");
    assert!(tpm.keys.lock().unwrap().is_empty(), "RSA key deleted after the reseal");
    assert_eq!(1, tpm.deleted.lock().unwrap().len());

    let v3 = vault(&home, &tpm);
    assert!(v3.try_load_silent().unwrap());
    assert_eq!(tag, v3.derive("t").unwrap());
}

#[test]
fn seal_that_does_not_read_back_keeps_the_rsa_wrap() {
    let _why = br_testwhy::why!("72e7fcc: failed unseal verification before write falls back to RSA mode 1 and keeps existing RSA key (agents.md 3.4)");
    let home = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    tpm.can_seal.store(true, Ordering::SeqCst);
    tpm.corrupt_unseal.store(true, Ordering::SeqCst);
    let v = vault(&home, &tpm);
    assert!(v.try_load_silent().unwrap());
    assert_eq!(1, key_file(&home)[4], "verify failed: RSA wrap written instead");
    let tag = v.derive("t").unwrap();

    let v2 = vault(&home, &tpm);
    assert!(v2.try_load_silent().unwrap());
    assert_eq!(1, key_file(&home)[4]);
    assert!(tpm.deleted.lock().unwrap().is_empty(), "RSA key kept");
    assert_eq!(tag, v2.derive("t").unwrap());
}

#[test]
fn unseal_errors_are_transient_or_key_lost() {
    let _why = br_testwhy::why!("72e7fcc: TPM unseal errors distinguish transient TBS codes from permanent KeyLost failures (agents.md 3.4)");
    let home = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    tpm.can_seal.store(true, Ordering::SeqCst);
    assert!(vault(&home, &tpm).try_load_silent().unwrap());

    *tpm.unseal_fail.lock().unwrap() = Some(0x8028_0922_u32 as i32);
    let v = vault(&home, &tpm);
    match v.try_load_silent() {
        Err(CryptoError::Cryptographic(m)) => assert!(m.contains("transient"), "{m}"),
        other => panic!("expected transient error, got {other:?}"),
    }

    *tpm.unseal_fail.lock().unwrap() = Some(0x8028_009F_u32 as i32);
    let v = vault(&home, &tpm);
    assert!(matches!(v.try_load_silent(), Err(CryptoError::KeyLost(_))));
}

#[test]
fn damaged_sealed_file_is_key_lost() {
    let _why = br_testwhy::why!("72e7fcc: truncated or trailing-byte-corrupted mode-4 sealed key file reports KeyLost (agents.md 3.4)");
    let home = TempHome::new(None);
    let tpm = Arc::new(FakeTpm::default());
    tpm.can_seal.store(true, Ordering::SeqCst);
    assert!(vault(&home, &tpm).try_load_silent().unwrap());
    let path = home.path().join("keys").join("datakey.bin");
    let mut file = fs::read(&path).unwrap();
    file.push(0);
    fs::write(&path, &file).unwrap();
    let v = vault(&home, &tpm);
    assert!(matches!(v.try_load_silent(), Err(CryptoError::KeyLost(_))));
}

#[test]
#[ignore]
fn real_tpm_seal_round_trip() {
    let _why = br_testwhy::why!("72e7fcc: real TBS TPM2_Create/Load/Unseal round-trips 32-byte key and rejects tampered sealed blob (agents.md 3.4)");
    use br_core::crypto::tpm_seal::tbs;
    assert!(tbs::available(), "TBS or the Windows storage key is not usable");
    let secret: Vec<u8> = (0u8..32).map(|i| i.wrapping_mul(37) ^ 0x5C).collect();
    let blob = tbs::seal(&secret).expect("seal");
    assert!(br_core::crypto::tpm_seal::blob_valid(&blob));
    assert_eq!(secret, tbs::unseal(&blob).expect("unseal"));
    let mut bad = blob.clone();
    let n = bad.len();
    bad[n / 3] ^= 0xFF;
    assert!(tbs::unseal(&bad).is_err());
}
