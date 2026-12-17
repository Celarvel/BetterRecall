// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Settings saves while the key vault is busy with the TPM.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::CoreHostOptions;
use br_core::crypto::{DpapiProvider, TpmProvider};
use br_core::{CancelToken, CoreHost};
use common::TempHome;

#[derive(Default)]
struct SlowTpm {
    slow: AtomicBool,
}

impl SlowTpm {
    fn pause(&self) {
        if self.slow.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_secs(3));
        }
    }
}

impl TpmProvider for SlowTpm {
    fn provider_available(&self) -> bool {
        true
    }
    fn ensure_key(&self, _name: &str) -> Result<(), i32> {
        Ok(())
    }
    fn encrypt(&self, _name: &str, plain: &[u8]) -> Result<Vec<u8>, i32> {
        Ok(plain.iter().map(|b| b ^ 0x5A).collect())
    }
    fn decrypt(&self, _name: &str, wrapped: &[u8]) -> Result<Vec<u8>, i32> {
        self.pause();
        Ok(wrapped.iter().map(|b| b ^ 0x5A).collect())
    }
    fn delete_key(&self, _name: &str) -> Result<(), i32> {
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

#[test]
fn settings_save_does_not_wait_for_a_tpm_health_check() {
    let _why = br_testwhy::why!("0.5.0 bug 5 Save hang: every settings save called migrate_if_needed, which waited on the vault gate held across TPM unwraps (load, health check); listener now re-wraps only when keyProtection changes, on its own thread");
    let h = TempHome::new(Some("tpm"));
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    let tpm = Arc::new(SlowTpm::default());
    host.keys().set_tpm_provider_for_test(tpm.clone());
    host.keys().set_dpapi_provider_for_test(Arc::new(FakeDpapi));
    host.keys()
        .set_sid_provider_for_test(|| Some("S-1-5-21-1-1-1-1001".to_string()));
    host.keys().set_keylost_retry_delay_for_test(Duration::ZERO);
    host.open_store(&CancelToken::none()).expect("open store");
    assert_eq!("tpm", host.keys().protection());

    tpm.slow.store(true, Ordering::SeqCst);
    let keys = host.keys().clone();
    let check = thread::spawn(move || keys.check_tpm_health());
    thread::sleep(Duration::from_millis(200));

    let t = Instant::now();
    let err = host
        .settings()
        .try_update(&serde_json::json!({"log": {"level": "debug"}}));
    let took = t.elapsed();
    assert!(err.is_none(), "save failed: {err:?}");
    let _ = check.join();
    assert!(
        took < Duration::from_secs(1),
        "settings save waited {took:?} for the TPM health check"
    );
}
