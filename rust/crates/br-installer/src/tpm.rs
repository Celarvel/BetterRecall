// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! The data folder's TPM wrapping key. It lives in the Platform Crypto Provider, outside the data
//! folder, so deleting the folder alone would leave it behind in the TPM.

use std::path::Path;

use br_contracts::full_path;
use sha2::{Digest, Sha256};
use windows::Win32::Security::Cryptography::{
    MS_PLATFORM_CRYPTO_PROVIDER, NCRYPT_FLAGS, NCRYPT_KEY_HANDLE, NCRYPT_PROV_HANDLE,
    NCryptDeleteKey, NCryptFreeObject, NCryptOpenKey, NCryptOpenStorageProvider,
};
use windows::core::PCWSTR;

/// Shared name used before per-folder names; other data folders may still use it, so it is never
/// deleted (`KeyVault::owned_tpm_key`).
pub const LEGACY_TPM_KEY_NAME: &str = "BetterRecall.DataKeyWrap";

/// `NTE_BAD_KEYSET`: no key by that name.
const NTE_BAD_KEYSET: i32 = 0x8009_0016_u32 as i32;

/// Same name as `KeyVault::tpm_key_name_for` in br-core: the legacy name, a dot, and 16
/// upper-case hex digits of SHA-256 over the full upper-case folder path.
pub fn tpm_key_name_for(home: &Path) -> String {
    let full = full_path(home).unwrap_or_else(|_| home.to_path_buf());
    let trimmed = full
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_uppercase();
    let digest = Sha256::digest(trimmed.as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02X}")).collect();
    format!("{LEGACY_TPM_KEY_NAME}.{hex}")
}

/// Deletes the data folder's TPM key. `Ok(false)` when there was none (or no TPM provider).
pub fn delete_key_for(home: &Path) -> Result<bool, i32> {
    let name = tpm_key_name_for(home);
    let name_w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut prov = NCRYPT_PROV_HANDLE::default();
    if unsafe { NCryptOpenStorageProvider(&mut prov, MS_PLATFORM_CRYPTO_PROVIDER, 0) }.is_err() {
        return Ok(false);
    }
    let mut key = NCRYPT_KEY_HANDLE::default();
    let opened = unsafe {
        NCryptOpenKey(
            prov,
            &mut key,
            PCWSTR(name_w.as_ptr()),
            Default::default(),
            NCRYPT_FLAGS(0),
        )
    };
    let result = match opened {
        Err(e) if e.code().0 == NTE_BAD_KEYSET => Ok(false),
        Err(e) => Err(e.code().0),
        // NCryptDeleteKey frees the handle, success or not.
        Ok(()) => unsafe { NCryptDeleteKey(key, 0) }
            .map(|()| true)
            .map_err(|e| e.code().0),
    };
    unsafe {
        let _ = NCryptFreeObject(prov.into());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_name_matches_br_core_scheme() {
        let a = tpm_key_name_for(Path::new(r"C:\Users\x\AppData\Local\BetterRecall"));
        let b = tpm_key_name_for(Path::new(r"c:\users\X\AppData\Local\BetterRecall\"));
        assert_eq!(a, b, "case and a trailing slash do not change the name");
        let suffix = a.strip_prefix("BetterRecall.DataKeyWrap.").expect("prefix");
        assert_eq!(suffix.len(), 16);
        assert!(
            suffix
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
        );
        assert_ne!(a, tpm_key_name_for(Path::new(r"C:\Other\BetterRecall")));
    }
}
