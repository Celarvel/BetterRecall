// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The data folder's TPM wrapping key.

use std::path::Path;

use br_contracts::full_path;
use sha2::{Digest, Sha256};
use windows::Win32::Security::Cryptography::{
    MS_PLATFORM_CRYPTO_PROVIDER, NCRYPT_FLAGS, NCRYPT_KEY_HANDLE, NCRYPT_PROV_HANDLE,
    NCryptDeleteKey, NCryptFreeObject, NCryptOpenKey, NCryptOpenStorageProvider,
};
use windows::core::PCWSTR;

pub const LEGACY_TPM_KEY_NAME: &str = "BetterRecall.DataKeyWrap";

const NTE_BAD_KEYSET: i32 = 0x8009_0016_u32 as i32;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyDelete {
    Deleted,
    NoKey,
    Unreachable(i32),
    Failed(i32),
}

impl KeyDelete {
    // PRIVACY: a TPM that can't be asked counts as a failure only when this data folder used a TPM key, so PCs without one report success.
    pub fn key_left(self, key_used: bool) -> bool {
        match self {
            Self::Deleted | Self::NoKey => false,
            Self::Unreachable(_) => key_used,
            Self::Failed(_) => true,
        }
    }
}

pub fn key_file_uses_tpm_key(home: &Path) -> bool {
    const RSA_KEY_IN_TPM: &[u8] = b"BRK1\x01";
    std::fs::read(br_contracts::DataPaths::key_file(home)).is_ok_and(|file| file.starts_with(RSA_KEY_IN_TPM))
}

// PRIVACY: Deletes only the SHA-256-scoped TPM wrapping key for this home folder so other keys stay untouched.
pub fn delete_key_for(home: &Path) -> KeyDelete {
    let name = tpm_key_name_for(home);
    let name_w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut prov = NCRYPT_PROV_HANDLE::default();
    // SAFETY: prov is a valid out-parameter, MS_PLATFORM_CRYPTO_PROVIDER is static UTF-16, and prov is freed below.
    if let Err(e) = unsafe { NCryptOpenStorageProvider(&mut prov, MS_PLATFORM_CRYPTO_PROVIDER, 0) } {
        return KeyDelete::Unreachable(e.code().0);
    }
    let mut key = NCRYPT_KEY_HANDLE::default();
    // SAFETY: prov is an open provider handle, key is a valid out-parameter, and name_w is NUL-terminated UTF-16.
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
        Err(e) if e.code().0 == NTE_BAD_KEYSET => KeyDelete::NoKey,
        Err(e) => KeyDelete::Unreachable(e.code().0),
        // SAFETY: NCryptOpenKey succeeded so key is valid; NCryptDeleteKey deletes the key and frees the handle.
        Ok(()) => match unsafe { NCryptDeleteKey(key, 0) } {
            Ok(()) => KeyDelete::Deleted,
            Err(e) => KeyDelete::Failed(e.code().0),
        },
    };
    // SAFETY: prov was opened by NCryptOpenStorageProvider above and is freed once here.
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
        let _why = br_testwhy::why!("094986a: uninstall TPM key deletion must match br-core per-home BetterRecall.DataKeyWrap.<16HEX> name (PRIVACY tpm.rs:31, agents.md 3.9)");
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
