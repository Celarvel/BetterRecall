// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::fs;
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use br_contracts::{AiDefaults, AiSettings, DataPaths, Settings};
use br_core::ApiKeyStore;
use br_core::crypto::{BlobCipher, CryptoError, HelloInterop, KeyVault, PasswordCheck, UnlockPassword};
use br_core::win32;
use chrono::{Duration as ChronoDuration, Utc};
use common::TempHome;
use windows::core::GUID;
use zeroize::Zeroizing;

fn new_home() -> TempHome {
    TempHome::new(None)
}

fn rand_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    win32::fill_random(&mut v);
    v
}

fn cipher(key: Vec<u8>) -> BlobCipher {
    BlobCipher::new(move || Ok(Zeroizing::new(key.clone())))
}

fn write_blob(c: &BlobCipher, dir: &Path, data: &[u8]) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let p = dir.join(format!("blob-{}.enc", SEQ.fetch_add(1, Ordering::Relaxed)));
    let mut w = c.open_write(&p).expect("open_write");
    let mut off = 0;
    let step = 7919;
    while off < data.len() {
        let n = step.min(data.len() - off);
        w.write_all(&data[off..off + n]).expect("write");
        off += n;
    }
    w.finish().expect("finish");
    p
}

#[test]
fn a_blob_is_read_in_pieces_from_any_place() {
    let _why = br_testwhy::why!("D-102: a replay is played from pieces read at any place; each piece must equal the file, and a changed, cut or extended file must be refused");
    let dir = new_home();
    let c = cipher(vec![7u8; 32]);
    let chunk = BlobCipher::CHUNK_BYTES;
    for size in [0, 1, chunk, chunk + 1, chunk * 3 + 77] {
        let data: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
        let p = write_blob(&c, dir.path(), &data);
        for at in [0, 1, chunk - 1, chunk, chunk * 2 + 5, size, size + 9] {
            for len in [1, 100, chunk, chunk * 2 + 3] {
                let (part, total) = c.read_at(&p, at as u64, len).unwrap();
                assert_eq!(size as u64, total);
                assert!(part == data[at.min(size)..(at + len).min(size)], "size {size} at {at} len {len}");
            }
        }
        let whole = std::fs::read(&p).unwrap();
        let end = whole.len();
        let mut changed = whole.clone();
        changed[end - 1] ^= 1;
        std::fs::write(&p, &changed).unwrap();
        assert!(size == 0 || c.read_at(&p, size as u64 - 1, 1).is_err(), "changed, size {size}");
        if size > chunk {
            std::fs::write(&p, &whole[..BlobCipher::HEADER_BYTES + chunk + BlobCipher::TAG_BYTES]).unwrap();
            assert!(c.read_at(&p, 0, 1).is_err(), "cut at a chunk edge, size {size}");
        }
        std::fs::remove_file(&p).unwrap();
    }
}

fn read_blob(c: &BlobCipher, p: &Path) -> Result<Vec<u8>, String> {
    let mut r = c.open_read(p).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    r.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn with_mode(mode: &str) -> Arc<Mutex<Settings>> {
    let mut s = Settings::default();
    s.security.key_protection = mode.to_string();
    Arc::new(Mutex::new(s))
}

fn settings_fn(s: &Arc<Mutex<Settings>>) -> impl Fn() -> Settings + Send + Sync + 'static {
    let c = s.clone();
    move || c.lock().unwrap().clone()
}

#[test]
fn round_trip() {
    let _why = br_testwhy::why!("documented: BlobCipher BRB1 64 KiB chunked AES-256-GCM format round-trips empty, boundary and multi-chunk payloads (agents.md 3.4)");
    let h = new_home();
    for size in [0usize, 1, 65_535, 65_536, 65_537, 3 * 65_536, 200_001] {
        let key = rand_bytes(32);
        let data = rand_bytes(size);
        let p = write_blob(&cipher(key.clone()), h.path(), &data);
        assert_eq!(data, read_blob(&cipher(key), &p).unwrap(), "size={size}");
        let chunks = 1.max(size.div_ceil(65_536));
        assert_eq!(
            (20 + size + chunks * 16) as u64,
            fs::metadata(&p).unwrap().len(),
            "size={size}"
        );
    }
}

#[test]
fn ciphertext_does_not_contain_plaintext() {
    let _why = br_testwhy::why!("documented: BlobCipher AES-256-GCM encrypted output contains no plaintext bytes on disk (agents.md 3.4)");
    let h = new_home();
    let data = "SECRET-PLAINTEXT ".repeat(1000).into_bytes();
    let p = write_blob(&cipher(rand_bytes(32)), h.path(), &data);
    let raw = fs::read(&p).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("SECRET"));
}

#[test]
fn tamper_throws() {
    let _why = br_testwhy::why!("documented: BlobCipher AES-256-GCM authentication rejects tampering in header, ciphertext or tag bytes (agents.md 3.4)");
    let h = new_home();
    for offset in [5isize, 25, 65_536 + 20 + 3, -1] {
        let key = rand_bytes(32);
        let p = write_blob(&cipher(key.clone()), h.path(), &rand_bytes(150_000));
        let mut bytes = fs::read(&p).unwrap();
        let idx = if offset < 0 {
            bytes.len() - 1
        } else {
            offset as usize
        };
        bytes[idx] ^= 0x01;
        fs::write(&p, &bytes).unwrap();
        assert!(read_blob(&cipher(key), &p).is_err(), "offset={offset}");
    }
}

#[test]
fn truncation_at_chunk_boundary_throws() {
    let _why = br_testwhy::why!("documented: BlobCipher AAD binds final-chunk flag so truncation at an exact 64 KiB chunk boundary fails decryption (agents.md 3.4)");
    let h = new_home();
    let key = rand_bytes(32);
    let p = write_blob(&cipher(key.clone()), h.path(), &rand_bytes(3 * 65_536 + 100));
    let bytes = fs::read(&p).unwrap();
    fs::write(&p, &bytes[..(20 + 2 * (65_536 + 16))]).unwrap();
    assert!(read_blob(&cipher(key), &p).is_err());
}

#[test]
fn truncation_mid_chunk_and_wrong_key_throw() {
    let _why = br_testwhy::why!("documented: BlobCipher rejects mid-chunk truncation and decryption with the wrong 256-bit key (agents.md 3.4)");
    let h = new_home();
    let key = rand_bytes(32);
    let p = write_blob(&cipher(key.clone()), h.path(), &rand_bytes(100_000));
    assert!(read_blob(&cipher(rand_bytes(32)), &p).is_err());
    let bytes = fs::read(&p).unwrap();
    fs::write(&p, &bytes[..(bytes.len() - 10)]).unwrap();
    assert!(read_blob(&cipher(key), &p).is_err());
}

#[test]
fn chunk_swap_throws() {
    let _why = br_testwhy::why!("documented: BlobCipher per-chunk nonce XOR with BE chunk index rejects reordered or swapped chunks (agents.md 3.4)");
    let h = new_home();
    let key = rand_bytes(32);
    let p = write_blob(&cipher(key.clone()), h.path(), &rand_bytes(3 * 65_536 + 5));
    let mut b = fs::read(&p).unwrap();
    let c = 65_536 + 16;
    let first = b[20..20 + c].to_vec();
    b.copy_within(20 + c..20 + 2 * c, 20);
    b[20 + c..20 + 2 * c].copy_from_slice(&first);
    fs::write(&p, &b).unwrap();
    assert!(read_blob(&cipher(key), &p).is_err());
}

#[test]
fn dpapi_creates_and_reloads_same_key() {
    let _why = br_testwhy::why!("documented: KeyVault DPAPI mode writes BRK1 mode-3 key file, reloads same key, and derives distinct HKDF subkeys (agents.md 3.4)");
    let h = new_home();
    let s = with_mode("dpapi");
    let a = {
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        assert_eq!("dpapi", v.protection());
        assert!(v.try_load_silent().unwrap());
        assert!(v.key_loaded());
        v.derive("x").unwrap().to_vec()
    };
    let b = {
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        assert!(v.try_load_silent().unwrap());
        let x = v.derive("x").unwrap().to_vec();
        assert_ne!(a, v.derive("y").unwrap().to_vec());
        x
    };
    assert_eq!(a, b);
    let file = fs::read(DataPaths::key_file(h.path())).unwrap();
    assert_eq!(b"BRK1", &file[..4]);
    assert_eq!(3, file[4]);
}

#[test]
fn passphrase_mode_waits_then_unlocks_and_rejects_wrong_passphrase() {
    let _why = br_testwhy::why!("documented: KeyVault passphrase mode waits for unlock_with_passphrase, rejects wrong passphrase, and reloads wrapped key (agents.md 3.4)");
    let h = new_home();
    let s = with_mode("passphrase");
    let a = {
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        assert!(!v.try_load_silent().unwrap());
        assert!(v.needs_passphrase());
        assert!(!v.key_loaded());
        assert!(v.unlock_with_passphrase("correct horse"));
        assert!(v.key_loaded());
        let derived = v.derive("x").unwrap().to_vec();
        assert!(!v.unlock_with_passphrase("other"));
        derived
    };
    let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
    assert_eq!("passphrase", v.protection());
    assert!(!v.try_load_silent().unwrap());
    assert!(!v.unlock_with_passphrase("wrong"));
    assert!(!v.key_loaded());
    assert!(v.unlock_with_passphrase("correct horse"));
    assert_eq!(a, v.derive("x").unwrap().to_vec());
}

#[test]
fn switching_dpapi_to_passphrase_keeps_the_key() {
    let _why = br_testwhy::why!("documented: switching keyProtection from dpapi to passphrase rewraps the existing data key without changing derived subkeys (agents.md 3.4)");
    let h = new_home();
    let s = with_mode("dpapi");
    let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
    assert!(v.try_load_silent().unwrap());
    let a = v.derive("x").unwrap().to_vec();
    s.lock().unwrap().security.key_protection = "passphrase".to_string();
    assert!(v.unlock_with_passphrase("pw-long-enough"));
    assert_eq!("passphrase", v.protection());
    let v2 = KeyVault::new(h.path(), settings_fn(&s), None, false);
    assert!(v2.unlock_with_passphrase("pw-long-enough"));
    assert_eq!(a, v2.derive("x").unwrap().to_vec());
}

#[test]
fn destroy_removes_key_file_and_memory() {
    let _why = br_testwhy::why!("documented: KeyVault destroy_key removes datakey.bin and clears in-memory key material so subkey derivation fails (agents.md 3.4)");
    let h = new_home();
    let s = with_mode("dpapi");
    let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
    assert!(v.try_load_silent().unwrap());
    v.destroy_key().unwrap();
    assert!(!v.key_loaded());
    assert!(!DataPaths::key_file(h.path()).exists());
    assert!(matches!(v.derive("x"), Err(CryptoError::InvalidState(_))));
}

#[test]
fn destroy_with_key_file_held_open_drops_the_key_and_never_reloads_it() {
    let _why = br_testwhy::why!("S4-3 (8fab01f): purge all could reuse old key if datakey.bin delete failed; destroy_key must drop RAM key and refuse reload until shredded (agents.md 5)");
    let h = new_home();
    let s = with_mode("dpapi");
    let kf = DataPaths::key_file(h.path());
    let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
    assert!(v.try_load_silent().unwrap());
    let old = v.derive("x").unwrap().to_vec();
    let holder = fs::File::open(&kf).unwrap();
    assert!(matches!(v.destroy_key(), Err(CryptoError::Io(_))));
    assert!(!v.key_loaded());
    assert!(matches!(v.derive("x"), Err(CryptoError::InvalidState(_))));
    assert!(v.try_load_silent().is_err(), "old key file must not be loaded");
    drop(holder);
    assert!(v.try_load_silent().unwrap());
    assert_ne!(old, v.derive("x").unwrap().to_vec(), "a new key must be created");
}

#[test]
fn damaged_key_file_reports_key_lost_and_purge_replaces_it() {
    let _why = br_testwhy::why!("bbb4259: truncated/garbled key files must report KeyLost (not needs_passphrase) and allow fresh creation after destroy_key (agents.md 3.4, 5)");
    for keep in [3usize, 6, 20] {
        let h = new_home();
        let s = with_mode("dpapi");
        let kf = DataPaths::key_file(h.path());
        if keep == 3 {
            fs::create_dir_all(kf.parent().unwrap()).unwrap();
            fs::write(&kf, [1u8, 2, 3]).unwrap();
        } else {
            {
                let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
                assert!(v.try_load_silent().unwrap());
            }
            let bytes = fs::read(&kf).unwrap();
            fs::write(&kf, &bytes[..keep]).unwrap();
        }
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        assert!(
            matches!(v.try_load_silent(), Err(CryptoError::KeyLost(_))),
            "keep={keep}"
        );
        assert!(!v.needs_passphrase(), "keep={keep}");
        v.destroy_key().unwrap();
        assert!(v.try_load_silent().unwrap(), "keep={keep}");
        assert_eq!("dpapi", v.protection(), "keep={keep}");
    }
}

#[test]
fn locked_key_file_is_io_error_then_loads_after_release() {
    let _why = br_testwhy::why!("C5 (7ca50f3): datakey.bin held by AV reported keylost instead of retryable storeerror; sharing violations must return CryptoError::Io (agents.md 5)");
    use std::os::windows::fs::OpenOptionsExt;
    let h = new_home();
    let s = with_mode("dpapi");
    let a = {
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        assert!(v.try_load_silent().unwrap());
        v.derive("x").unwrap().to_vec()
    };
    let kf = DataPaths::key_file(h.path());
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&kf).unwrap();
    let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
    assert!(matches!(v.try_load_silent(), Err(CryptoError::Io(_))));
    assert!(!v.needs_passphrase());
    assert!(!v.would_set_passphrase());
    assert!(matches!(v.try_load_silent(), Err(CryptoError::Io(_))));
    drop(lock);
    assert!(v.try_load_silent().unwrap());
    assert_eq!("dpapi", v.protection());
    assert_eq!(a, v.derive("x").unwrap().to_vec());
}

#[test]
fn argon2id_matches_rfc9106_shape_and_is_deterministic() {
    let _why = br_testwhy::why!("documented: KeyVault Argon2id KDF produces deterministic 32-byte keys sensitive to password, salt and iterations (agents.md 3.4)");
    let salt = [0u8; 16];
    let salt2 = [1u8; 16];
    let a = KeyVault::argon("pw", &salt, 8192, 1, 1).unwrap();
    let b = KeyVault::argon("pw", &salt, 8192, 1, 1).unwrap();
    assert_eq!(*a, *b);
    assert_ne!(*a, *KeyVault::argon("pw2", &salt, 8192, 1, 1).unwrap());
    assert_ne!(*a, *KeyVault::argon("pw", &salt2, 8192, 1, 1).unwrap());
    assert_ne!(*a, *KeyVault::argon("pw", &salt, 8192, 2, 1).unwrap());
    assert_eq!(32, a.len());
    let hex: String = a.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        "5eac64aaaa7e1585a5159ab311bb2070591a10337cb4c0a5165bacecc6a67635",
        hex
    );
}

#[test]
fn winrt_parameterized_iid_matches_known_value() {
    let _why = br_testwhy::why!("documented: HelloInterop WinRT parameterized IID derivation must match Windows UserConsentVerifier GUID for raw COM interop (agents.md 3.4)");
    assert_eq!(
        GUID::from_u128(0xcdb5efb3_5788_509d_9be1_71ccb8a3362a),
        HelloInterop::parameterized_iid("pinterface({9fc2b0bb-e446-44e2-aa61-9cab8f636af2};b1)")
    );
    assert_eq!(
        GUID::from_u128(0xfd596ffd_2318_558f_9dbe_d21df43764a5),
        HelloInterop::iid_async_op_result()
    );
}

#[test]
fn hello_availability_check_returns_without_prompt() {
    let _why = br_testwhy::why!("SAFETY tag (hello_interop.rs): sole test exercising WinRT UserConsentVerifier::CheckAvailabilityAsync FFI without blocking or prompting");
    let _available = HelloInterop::check_available();
}

#[test]
fn tpm_key_name_is_per_data_folder_and_never_the_legacy_shared_name() {
    let _why = br_testwhy::why!("29a8ddf, 9f158b6: dev/test agents shared one TPM key name and destroyed installed keys; name must be BetterRecall.DataKeyWrap.<16 hex> per home (agents.md 3.4, 5)");
    let a = KeyVault::tpm_key_name_for(Path::new(r"C:\Users\x\AppData\Local\BetterRecall"));
    assert!(a.starts_with(&format!("{}.", KeyVault::LEGACY_TPM_KEY_NAME)));
    assert_eq!(KeyVault::LEGACY_TPM_KEY_NAME.len() + 17, a.len());
    assert_eq!(
        a,
        KeyVault::tpm_key_name_for(Path::new(r"c:\users\x\appdata\local\betterrecall\"))
    );
    assert_ne!(
        a,
        KeyVault::tpm_key_name_for(Path::new(r"C:\Users\x\AppData\Local\Temp\h-1"))
    );
}

#[test]
fn destroy_deletes_only_this_folders_own_tpm_key() {
    let _why = br_testwhy::why!("29a8ddf: purge must delete only this home folder's scoped TPM key and never the legacy shared key name (agents.md 2.1, 3.4, 5)");
    let own = KeyVault::tpm_key_name_for(Path::new(r"K:\t\h-1"));
    assert_eq!(Some(own.as_str()), KeyVault::owned_tpm_key(&own));
    assert_eq!(None, KeyVault::owned_tpm_key(KeyVault::LEGACY_TPM_KEY_NAME));
}

#[test]
fn tpm_name_is_read_from_a_tpm_key_file_only() {
    let _why = br_testwhy::why!("documented: BRK1 key file format stores the TPM key name only in mode-1 TPM wrap payloads (agents.md 3.4)");
    let name = b"BetterRecall.DataKeyWrap";
    let mut file = vec![0u8; 7 + name.len() + 4 + 3];
    file[..4].copy_from_slice(b"BRK1");
    file[4] = 1;
    file[5..7].copy_from_slice(&(name.len() as u16).to_le_bytes());
    file[7..7 + name.len()].copy_from_slice(name);
    assert_eq!(
        Some(KeyVault::LEGACY_TPM_KEY_NAME.to_string()),
        KeyVault::tpm_name_in_file(&file)
    );
    file[4] = 3;
    assert_eq!(None, KeyVault::tpm_name_in_file(&file));
    assert_eq!(None, KeyVault::tpm_name_in_file(&[1, 2]));
}

#[test]
#[ignore = "needs TPM hardware"]
fn dpapi_destroy_leaves_a_tpm_key_it_does_not_own() {
    let _why = br_testwhy::why!("29a8ddf: destroying a DPAPI-protected vault must never delete an unrelated TPM key in the Platform Crypto Provider (agents.md 3.4, 5)");
    let other = format!("BetterRecall.Test.{:08x}", std::process::id());
    win32::tpm_ensure_key(&other).expect("create test tpm key");
    let h = new_home();
    let s = with_mode("dpapi");
    let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
    v.try_load_silent().unwrap();
    v.destroy_key().unwrap();
    let still_exists = win32::tpm_key_exists(&other).unwrap();
    let _ = win32::tpm_delete_key(&other);
    assert!(still_exists);
}

#[test]
#[ignore = "needs TPM hardware"]
fn tpm_wrap_round_trip_when_enabled() {
    let _why = br_testwhy::why!("documented: KeyVault TPM mode wraps, reloads same key, and deletes its own TPM key on destroy (agents.md 3.4)");
    let h = new_home();
    let s = with_mode("tpm");
    let name = format!("BetterRecall.Test.rt.{:08x}", std::process::id());
    let a = {
        let v = KeyVault::new(h.path(), settings_fn(&s), Some(name.clone()), false);
        assert!(v.try_load_silent().unwrap());
        assert_eq!("tpm", v.protection());
        v.derive("x").unwrap().to_vec()
    };
    {
        let v = KeyVault::new(h.path(), settings_fn(&s), Some(name.clone()), false);
        assert!(v.try_load_silent().unwrap());
        assert_eq!(a, v.derive("x").unwrap().to_vec());
        v.destroy_key().unwrap();
    }
    assert!(!win32::tpm_key_exists(&name).unwrap());
}

#[test]
fn set_verify_and_clear() {
    let _why = br_testwhy::why!("documented: UnlockPassword sets, case-sensitively verifies, and clears keys/unlock.bin (agents.md 3.4)");
    let h = new_home();
    let now = Arc::new(Mutex::new(Utc::now()));
    let now_c = now.clone();
    let pw = UnlockPassword::with_options(
        h.path(),
        Arc::new(move || *now_c.lock().unwrap()),
        1024,
        1,
        1,
    );
    assert!(!pw.is_set());
    assert_eq!(PasswordCheck::NotSet, pw.verify(Some("anything")));
    pw.set("correct horse").unwrap();
    assert!(pw.is_set());
    assert_eq!(PasswordCheck::Ok, pw.verify(Some("correct horse")));
    assert_eq!(PasswordCheck::Wrong, pw.verify(Some("Correct horse")));
    assert_eq!(PasswordCheck::Wrong, pw.verify(Some("")));
    pw.clear().unwrap();
    assert!(!pw.is_set());
    assert!(!DataPaths::unlock_password_file(h.path()).exists());
}

#[test]
fn file_holds_no_password_and_new_salt_each_time() {
    let _why = br_testwhy::why!("documented: keys/unlock.bin BRU1 stores salted Argon2id hash with fresh 16-byte salt and never stores plaintext password (agents.md 3.4)");
    let h = new_home();
    let pw = UnlockPassword::with_options(h.path(), Arc::new(Utc::now), 1024, 1, 1);
    pw.set("correct horse").unwrap();
    let a = fs::read(DataPaths::unlock_password_file(h.path())).unwrap();
    assert!(!String::from_utf8_lossy(&a).contains("correct"));
    let u16_bytes: Vec<u8> = "correct"
        .encode_utf16()
        .flat_map(|c| c.to_le_bytes())
        .collect();
    assert!(!a.windows(u16_bytes.len()).any(|w| w == u16_bytes.as_slice()));
    pw.set("correct horse").unwrap();
    let b = fs::read(DataPaths::unlock_password_file(h.path())).unwrap();
    assert_ne!(a, b);
}

#[test]
fn rate_limit_after_five_wrong_tries_survives_restart_and_doubles() {
    let _why = br_testwhy::why!("documented: UnlockPassword allows 5 free tries then enforces 30 s doubling lockout up to 900 s persisting across restart (agents.md 3.4)");
    let h = new_home();
    let now = Arc::new(Mutex::new(Utc::now()));
    let mk = || {
        let c = now.clone();
        UnlockPassword::with_options(h.path(), Arc::new(move || *c.lock().unwrap()), 1024, 1, 1)
    };
    let pw = mk();
    pw.set("secret-1").unwrap();
    for _ in 0..4 {
        assert_eq!(PasswordCheck::Wrong, pw.verify(Some("nope")));
    }
    assert_eq!(0, pw.retry_after_seconds());
    assert_eq!(PasswordCheck::Wrong, pw.verify(Some("nope")));
    assert_eq!(30, pw.retry_after_seconds());

    let again = mk();
    assert_eq!(PasswordCheck::Throttled, again.verify(Some("secret-1")));
    *now.lock().unwrap() += ChronoDuration::seconds(31);
    assert_eq!(PasswordCheck::Wrong, again.verify(Some("nope")));
    assert_eq!(60, again.retry_after_seconds());
    *now.lock().unwrap() += ChronoDuration::seconds(61);
    assert_eq!(PasswordCheck::Ok, again.verify(Some("secret-1")));
    assert_eq!(PasswordCheck::Wrong, again.verify(Some("nope")));
    assert_eq!(0, again.retry_after_seconds());
}

#[test]
fn a_clock_set_forward_does_not_end_the_wait_r5_10() {
    let _why = br_testwhy::why!("0.8.0 r5 10: setting the Windows clock forward ended the wait after wrong passwords; the wait runs on the running time of Windows");
    let h = new_home();
    let wall = Arc::new(Mutex::new(Utc::now()));
    let up = Arc::new(std::sync::atomic::AtomicI64::new(5_000));
    let (w, u) = (wall.clone(), up.clone());
    let clock = br_core::crypto::unlock_password::steady_clock(
        move || *w.lock().unwrap(),
        move || u.load(std::sync::atomic::Ordering::SeqCst),
    );
    let pw = UnlockPassword::with_options(h.path(), clock, 1024, 1, 1);
    pw.set("secret-1").unwrap();
    for _ in 0..5 {
        assert_eq!(PasswordCheck::Wrong, pw.verify(Some("nope")));
    }
    *wall.lock().unwrap() += ChronoDuration::days(2);
    assert_eq!(30, pw.retry_after_seconds());
    assert_eq!(PasswordCheck::Throttled, pw.verify(Some("secret-1")));
    up.fetch_add(31_000, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(PasswordCheck::Ok, pw.verify(Some("secret-1")));
}

#[test]
fn damaged_file_counts_as_not_set() {
    let _why = br_testwhy::why!("8b24383: missing or damaged keys/unlock.bin must report NotSet so password unlock falls back cleanly to Windows Hello (agents.md 3.4, 5)");
    let h = new_home();
    let path = DataPaths::unlock_password_file(h.path());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, [1u8, 2, 3]).unwrap();
    let pw = UnlockPassword::with_options(h.path(), Arc::new(Utc::now), 1024, 1, 1);
    assert_eq!(PasswordCheck::NotSet, pw.verify(Some("x")));
}

#[test]
fn new_password_rule() {
    let _why = br_testwhy::why!("documented: unlock password validation requires 6 to 256 characters and rejects blank whitespace (agents.md 2.2, 3.4)");
    assert!(!UnlockPassword::valid_new("12345"));
    assert!(UnlockPassword::valid_new("123456"));
    assert!(!UnlockPassword::valid_new("      "));
}

#[test]
fn passphrase_tries_are_throttled_like_the_unlock_password() {
    let _why = br_testwhy::why!("6368726: key passphrase tries were unthrottled; KeyVault must enforce 5 free tries then 30 s doubling backoff without running Argon2id (agents.md 3.4, 5)");
    let h = new_home();
    let s = with_mode("passphrase");
    {
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        assert!(v.unlock_with_passphrase("correct horse"));
    }
    let vault = KeyVault::new(h.path(), settings_fn(&s), None, false);
    let now = Arc::new(Mutex::new(Utc::now()));
    let now_c = now.clone();
    vault.set_now_for_test(move || *now_c.lock().unwrap());
    for i in 0..UnlockPassword::FREE_TRIES {
        assert!(!vault.unlock_with_passphrase(&format!("wrong {i}")));
    }
    assert_eq!(30, vault.passphrase_retry_after_seconds());
    assert!(!vault.unlock_with_passphrase("correct horse"));
    assert!(!vault.key_loaded());
    *now.lock().unwrap() += ChronoDuration::seconds(31);
    assert_eq!(0, vault.passphrase_retry_after_seconds());
    assert!(vault.unlock_with_passphrase("correct horse"));
    assert_eq!(0, vault.passphrase_retry_after_seconds());
}

#[test]
fn key_vault_passphrase_lockout_caps_on_backward_clock_step_s4_15() {
    let _why = br_testwhy::why!("S4-15 (2086149): backward clock step stretched passphrase lockout past max wait; lockout end must cap at now+MAX_WAIT_SECONDS (agents.md 5)");
    let h = new_home();
    let s = with_mode("passphrase");
    {
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        assert!(v.unlock_with_passphrase("correct horse"));
    }
    let vault = KeyVault::new(h.path(), settings_fn(&s), None, false);
    let now = Arc::new(Mutex::new(Utc::now()));
    let now_c = now.clone();
    vault.set_now_for_test(move || *now_c.lock().unwrap());
    for i in 0..UnlockPassword::FREE_TRIES {
        assert!(!vault.unlock_with_passphrase(&format!("wrong {i}")));
    }
    assert_eq!(30, vault.passphrase_retry_after_seconds());
    *now.lock().unwrap() -= ChronoDuration::hours(3);
    assert_eq!(
        UnlockPassword::MAX_WAIT_SECONDS,
        vault.passphrase_retry_after_seconds()
    );
    assert!(!vault.unlock_with_passphrase("correct horse"));
    *now.lock().unwrap() += ChronoDuration::seconds(i64::from(UnlockPassword::MAX_WAIT_SECONDS) + 1);
    assert_eq!(0, vault.passphrase_retry_after_seconds());
    assert!(vault.unlock_with_passphrase("correct horse"));
}

#[test]
fn missing_key_file_next_to_data_is_lost_and_no_new_key_is_written() {
    let _why = br_testwhy::why!("bbb4259: missing datakey.bin next to store.db was silently replaced causing permanent storeerror; must return KeyLost and write no key (agents.md 3.4, 5)");
    let h = new_home();
    let s = with_mode("dpapi");
    let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
    fs::write(DataPaths::store_db(h.path()), [1u8, 2, 3]).unwrap();
    assert!(matches!(v.try_load_silent(), Err(CryptoError::KeyLost(_))));
    assert!(!DataPaths::key_file(h.path()).exists());

    s.lock().unwrap().security.key_protection = "passphrase".to_string();
    assert!(!v.needs_passphrase());
    assert!(!v.unlock_with_passphrase("whatever1"));
    assert!(!DataPaths::key_file(h.path()).exists());

    fs::remove_file(DataPaths::store_db(h.path())).unwrap();
    fs::create_dir_all(DataPaths::keyframes_dir(h.path())).unwrap();
    fs::write(DataPaths::keyframes_dir(h.path()).join("2026-11.db"), [1u8]).unwrap();
    s.lock().unwrap().security.key_protection = "dpapi".to_string();
    assert!(matches!(v.try_load_silent(), Err(CryptoError::KeyLost(_))));
}

#[test]
fn truncated_passphrase_key_file_is_lost_not_locked() {
    let _why = br_testwhy::why!("bbb4259: truncated passphrase key file fell into needs_passphrase loop; must validate payload upfront and report KeyLost (agents.md 3.4, 5)");
    let h = new_home();
    let s = with_mode("passphrase");
    {
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        assert!(v.unlock_with_passphrase("correct horse"));
    }
    let kf = DataPaths::key_file(h.path());
    let bytes = fs::read(&kf).unwrap();
    fs::write(&kf, &bytes[..40]).unwrap();
    let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
    assert!(!v.needs_passphrase());
    assert!(matches!(v.try_load_silent(), Err(CryptoError::KeyLost(_))));
    assert!(!v.unlock_with_passphrase("correct horse"));
}

#[test]
fn payload_checks_per_mode() {
    let _why = br_testwhy::why!("bbb4259: BRK1 upfront payload validation per mode and TPM transient vs permanent HRESULT classification (agents.md 3.4, 5)");
    let f = |mode: u8, payload: &[u8]| -> Vec<u8> {
        let mut v = Vec::with_capacity(5 + payload.len());
        v.extend_from_slice(b"BRK1");
        v.push(mode);
        v.extend_from_slice(payload);
        v
    };
    assert!(!KeyVault::payload_valid(&f(3, &[]), KeyVault::MODE_DPAPI));
    assert!(!KeyVault::payload_valid(
        &f(3, &[10, 0, 0, 0, 1, 2]),
        KeyVault::MODE_DPAPI
    ));
    assert!(KeyVault::payload_valid(
        &f(3, &[2, 0, 0, 0, 1, 2]),
        KeyVault::MODE_DPAPI
    ));
    assert!(!KeyVault::payload_valid(
        &f(1, &[1, 0, b'k', 4, 0, 0, 0, 1]),
        KeyVault::MODE_TPM
    ));
    assert!(KeyVault::payload_valid(
        &f(1, &[1, 0, b'k', 1, 0, 0, 0, 9]),
        KeyVault::MODE_TPM
    ));
    assert!(!KeyVault::payload_valid(
        &f(2, &[0u8; 50]),
        KeyVault::MODE_PASSPHRASE
    ));
    assert!(KeyVault::tpm_transient(0x8028_0800_u32 as i32));
    assert!(!KeyVault::tpm_transient(0x8028_0400_u32 as i32));
    assert!(!KeyVault::tpm_transient(0x8009_0005_u32 as i32));
}

#[test]
fn lockout_survives_no_clock_step_back() {
    let _why = br_testwhy::why!("documented: UnlockPassword clamps stored lockout end > 900 s ahead after backward clock step to now+900 s (agents.md 3.4)");
    let h = new_home();
    let now = Arc::new(Mutex::new(Utc::now()));
    let now_c = now.clone();
    let pw = UnlockPassword::with_options(
        h.path(),
        Arc::new(move || *now_c.lock().unwrap()),
        1024,
        1,
        1,
    );
    pw.set("open sesame").unwrap();
    for _ in 0..10 {
        let wait = pw.retry_after_seconds() as i64 + 1;
        *now.lock().unwrap() += ChronoDuration::seconds(wait);
        assert_eq!(PasswordCheck::Wrong, pw.verify(Some("nope")));
    }
    assert_eq!(UnlockPassword::MAX_WAIT_SECONDS, pw.retry_after_seconds());
    *now.lock().unwrap() -= ChronoDuration::hours(5);
    assert_eq!(UnlockPassword::MAX_WAIT_SECONDS, pw.retry_after_seconds());
    *now.lock().unwrap() += ChronoDuration::seconds(UnlockPassword::MAX_WAIT_SECONDS as i64 + 1);
    assert_eq!(0, pw.retry_after_seconds());
    assert_eq!(PasswordCheck::Ok, pw.verify(Some("open sesame")));
}

#[test]
fn short_passphrase_neither_creates_nor_rewraps_the_key() {
    let _why = br_testwhy::why!("documented: new data-key passphrase must be 8 to 1024 non-blank chars for both initial wrap and rewrap (agents.md 2.2, 3.4)");
    let h = new_home();
    let s = with_mode("passphrase");
    {
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        assert!(!v.try_load_silent().unwrap());
        assert!(v.would_set_passphrase());
        assert!(!v.unlock_with_passphrase("x"));
        assert!(!v.key_loaded());
        assert!(v.unlock_with_passphrase("a longer passphrase"));
    }
    let h2 = new_home();
    let s2 = with_mode("dpapi");
    let v2 = KeyVault::new(h2.path(), settings_fn(&s2), None, false);
    assert!(v2.try_load_silent().unwrap());
    s2.lock().unwrap().security.key_protection = "passphrase".to_string();
    assert!(!v2.unlock_with_passphrase("y"));
    assert_eq!(KeyVault::MODE_DPAPI, v2.protection());
    assert!(v2.unlock_with_passphrase("long enough"));
    assert_eq!(KeyVault::MODE_PASSPHRASE, v2.protection());
    assert!(!v2.would_set_passphrase());
    assert!(KeyVault::valid_new_passphrase("12345678"));
    assert!(!KeyVault::valid_new_passphrase("        "));
}

#[test]
fn hmac_sha256_matches_rfc_4231() {
    let _why = br_testwhy::why!("C-7 (8dbf9cf): shared zeroizing HMAC-SHA256 primitive used by SettingsGuard and audit query hashing must match RFC 4231 vectors (agents.md 3.4)");
    let hex = |b: [u8; 32]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    assert_eq!(
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
        hex(br_core::win32::hmac_sha256(b"Jefe", b"what do ya want for nothing?"))
    );
    assert_eq!(
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
        hex(br_core::win32::hmac_sha256(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        ))
    );
}

#[test]
fn api_key_store_and_legacy_provider_binding() {
    let _why = br_testwhy::why!("1617602, cf515a5: API key was sent to changed provider/endpoint; BRA2 binds provider+endpoint and legacy BRA1 binds by key prefix (agents.md 3.4, 5)");
    let h = TempHome::new(Some("dpapi"));
    let ks = ApiKeyStore::new(h.path());
    let ai = AiSettings {
        provider: AiDefaults::GEMINI.to_string(),
        ..Default::default()
    };

    assert_eq!(Some(AiDefaults::CLAUDE), ApiKeyStore::legacy_provider("sk-ant-abc"));
    assert_eq!(Some(AiDefaults::GEMINI), ApiKeyStore::legacy_provider("AIzaSyTest"));
    assert_eq!(Some(AiDefaults::OPEN_AI), ApiKeyStore::legacy_provider("sk-proj-123"));
    assert_eq!(None, ApiKeyStore::legacy_provider("other-key"));

    ks.set("AIza-fake-test-key", &ai).unwrap();
    assert_eq!(Some("AIza-fake-test-key".to_string()), ks.read(&ai));

    let mut claude_ai = ai.clone();
    claude_ai.provider = AiDefaults::CLAUDE.to_string();
    assert!(ks.read(&claude_ai).is_none());

    let blob = br_core::win32::dpapi_protect(b"AIzaLegacyTestKey", "legacy key").unwrap();
    let mut raw = b"BRA1".to_vec();
    raw.extend_from_slice(&blob);
    fs::write(DataPaths::ai_key_file(h.path()), raw).unwrap();
    assert_eq!(Some("AIzaLegacyTestKey".to_string()), ks.read(&ai));
    assert!(ks.read(&claude_ai).is_none());
    let mut custom_ep = ai.clone();
    custom_ep.endpoint = "https://example.com".to_string();
    assert!(ks.read(&custom_ep).is_none());
}

#[test]
fn delete_everything_waits_for_a_recovery_file_in_use() {
    let _why = br_testwhy::why!("sweep21 C5: a recovery code file held for a moment by another program survived Delete everything without a word, so the old code still counted as set although it no longer fits the new data; the delete is tried again for 2 seconds");
    let h = TempHome::new(None);
    let kv = KeyVault::new(
        h.path(),
        || {
            let mut s = Settings::default();
            s.security.key_protection = "dpapi".into();
            s
        },
        None,
        false,
    );
    kv.set_argon_params_for_test(8192, 1, 1);
    kv.try_load_silent().unwrap();
    kv.create_recovery_code().unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(DataPaths::recovery_key_file(h.path()))
        .unwrap();
    std::thread::scope(|s| {
        s.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(held);
        });
        kv.destroy_key().unwrap();
    });
    assert!(!kv.has_recovery_code().unwrap());
}

#[test]
fn wrong_passwords_are_counted_while_the_file_is_held() {
    let _why = br_testwhy::why!("sweep21 C12: while another program held the unlock password file, wrong tries were not counted and never had to wait; they are counted in memory too");
    let h = TempHome::new(None);
    let pw = UnlockPassword::with_options(h.path(), Arc::new(Utc::now), 64, 1, 1);
    pw.set("correct horse").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(DataPaths::unlock_password_file(h.path()))
        .unwrap();
    for _ in 0..5 {
        assert_eq!(PasswordCheck::Wrong, pw.verify(Some("guess")));
    }
    assert_eq!(PasswordCheck::Throttled, pw.verify(Some("guess")));
    assert!(pw.retry_after_seconds() > 0);
    let pw = UnlockPassword::with_options(h.path(), Arc::new(Utc::now), 64, 1, 1);
    assert_eq!(PasswordCheck::Throttled, pw.verify(Some("guess")), "N6: a restart of the agent gave new tries");
    drop(held);
    assert_eq!(PasswordCheck::Throttled, pw.verify(Some("correct horse")));
    pw.set("correct horse").unwrap();
    assert_eq!(PasswordCheck::Ok, pw.verify(Some("correct horse")));
}

#[test]
fn wrong_recovery_codes_are_counted_while_the_file_is_held() {
    let _why = br_testwhy::why!("N6: the count of wrong recovery codes was only in the recovery file, so a program that held it gave tries without a wait; the count goes into a second file then");
    let h = TempHome::new(None);
    let s = with_mode("dpapi");
    let open = || {
        let v = KeyVault::new(h.path(), settings_fn(&s), None, false);
        v.try_load_silent().unwrap();
        v
    };
    let kv = open();
    let code = kv.create_recovery_code().unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(DataPaths::recovery_key_file(h.path()))
        .unwrap();
    for _ in 0..5 {
        assert!(!kv.check_recovery_code("WRONG").unwrap());
    }
    let kv = open();
    assert!(kv.recovery_retry_after_seconds() > 0);
    drop(held);
    assert!(!kv.check_recovery_code(&code).unwrap(), "the wait still applies");
    let code = kv.create_recovery_code().unwrap();
    assert!(kv.check_recovery_code(&code).unwrap());
}
