// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Win32, DPAPI, memory-locking, and NCrypt TPM bindings used by stage A1.

pub use br_contracts::edition::windows_build;
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{GetLastError, HLOCAL, LocalFree};
use windows::Win32::Globalization::{FoldStringW, MAP_COMPOSITE, NormalizationC, NORM_FORM, NormalizationKC, NormalizeString};
use windows::Win32::Security::Cryptography::{
    BCRYPT_OAEP_PADDING_INFO, BCRYPT_RSA_ALGORITHM, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    BCryptGenRandom, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    CRYPTPROTECTMEMORY_SAME_PROCESS, CryptProtectData, CryptProtectMemory, CryptUnprotectData,
    CryptUnprotectMemory, MS_PLATFORM_CRYPTO_PROVIDER, NCRYPT_ALLOW_DECRYPT_FLAG,
    NCRYPT_EXPORT_POLICY_PROPERTY, NCRYPT_FLAGS, NCRYPT_KEY_HANDLE, NCRYPT_KEY_USAGE_PROPERTY,
    NCRYPT_LENGTH_PROPERTY, NCRYPT_PAD_OAEP_FLAG, NCRYPT_PROV_HANDLE, NCryptCreatePersistedKey,
    NCryptDecrypt, NCryptDeleteKey, NCryptEncrypt, NCryptFinalizeKey, NCryptFreeObject,
    NCryptOpenKey, NCryptOpenStorageProvider, NCryptSetProperty,
};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualLock,
    VirtualUnlock,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};
use windows::core::{PCWSTR, w};
use zeroize::Zeroize;

pub use br_contracts::atomic_file::{replace_file, win32_to_io};

pub fn move_durable(source: &Path, target: &Path) -> io::Result<()> {
    let src_w: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: src_w and dst_w are NUL-terminated UTF-16 paths valid for the duration of MoveFileExW.
    unsafe {
        MoveFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|_| {
        // SAFETY: GetLastError has no preconditions and reads this thread's last-error slot.
        let code = unsafe { GetLastError().0 };
        io::Error::new(
            io::Error::from_raw_os_error(code as i32).kind(),
            format!("Rename failed (error {code})."),
        )
    })
}

pub fn move_new(source: &Path, target: &Path) -> io::Result<()> {
    let src_w: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: src_w and dst_w are NUL-terminated UTF-16 paths valid for the duration of MoveFileExW.
    unsafe { MoveFileExW(PCWSTR(src_w.as_ptr()), PCWSTR(dst_w.as_ptr()), MOVEFILE_WRITE_THROUGH) }
        .map_err(win32_to_io)
}

pub fn move_replace(source: &Path, target: &Path) -> io::Result<()> {
    let src_w: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: src_w and dst_w are NUL-terminated UTF-16 paths valid for the duration of MoveFileExW.
    unsafe {
        MoveFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING,
        )
    }
    .map_err(win32_to_io)
}

pub fn fill_random(buf: &mut [u8]) {
    if buf.is_empty() {
        return;
    }
    // SAFETY: buf is a valid writable byte slice for the system RNG.
    let status = unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(status.is_ok(), "BCryptGenRandom failed");
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut out = [0u8; 20];
    sha1_rfc3174(data, &mut out);
    out
}

fn sha1_rfc3174(data: &[u8], out: &mut [u8; 20]) {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((data.len() + 9 + 63) & !63);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
}

pub unsafe fn alloc_page(size: usize) -> *mut u8 {
    // SAFETY: VirtualAlloc reserves and commits zeroed read-write pages; non-null is asserted before returning.
    let ptr = unsafe { VirtualAlloc(None, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
    assert!(!ptr.is_null(), "VirtualAlloc failed");
    ptr.cast::<u8>()
}

pub unsafe fn free_page(ptr: *mut u8) {
    if !ptr.is_null() {
        // SAFETY: caller guarantees ptr was returned by alloc_page and is no longer referenced.
        let _ = unsafe { VirtualFree(ptr.cast::<c_void>(), 0, MEM_RELEASE) };
    }
}

pub unsafe fn virtual_lock(ptr: *const u8, size: usize) -> Result<(), u32> {
    // SAFETY: caller guarantees [ptr, ptr + size) is a live committed allocation; GetLastError reads thread-local error state.
    unsafe { VirtualLock(ptr.cast::<c_void>(), size) }.map_err(|_| unsafe { GetLastError().0 })
}

pub unsafe fn virtual_unlock(ptr: *const u8, size: usize) {
    // SAFETY: caller guarantees [ptr, ptr + size) is a live committed allocation previously locked.
    let _ = unsafe { VirtualUnlock(ptr.cast::<c_void>(), size) };
}

pub unsafe fn crypt_protect_memory(ptr: *mut u8, size: u32) -> Result<(), u32> {
    // SAFETY: caller guarantees [ptr, ptr + size) is a valid writable buffer with size a multiple of CRYPTPROTECTMEMORY_BLOCK_SIZE.
    unsafe { CryptProtectMemory(ptr.cast::<c_void>(), size, CRYPTPROTECTMEMORY_SAME_PROCESS) }
        // SAFETY: GetLastError has no preconditions and reads this thread's last-error slot.
        .map_err(|_| unsafe { GetLastError().0 })
}

pub unsafe fn crypt_unprotect_memory(ptr: *mut u8, size: u32) -> Result<(), u32> {
    // SAFETY: caller guarantees [ptr, ptr + size) is a valid writable buffer previously encrypted by CryptProtectMemory.
    unsafe { CryptUnprotectMemory(ptr.cast::<c_void>(), size, CRYPTPROTECTMEMORY_SAME_PROCESS) }
        // SAFETY: GetLastError has no preconditions and reads this thread's last-error slot.
        .map_err(|_| unsafe { GetLastError().0 })
}

pub fn dpapi_protect(data: &[u8], description: &str) -> Result<Vec<u8>, u32> {
    let desc_w: Vec<u16> = description.encode_utf16().chain(Some(0)).collect();
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input borrows data without mutation, desc_w is NUL-terminated UTF-16, and output receives a LocalAlloc buffer.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR(desc_w.as_ptr()),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    // SAFETY: GetLastError has no preconditions and reads this thread's last-error slot.
    .map_err(|_| unsafe { GetLastError().0 })?;
    // SAFETY: CryptProtectData succeeded and allocated output.pbData of length output.cbData bytes, freed here via LocalFree.
    let bytes = unsafe {
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let v = slice.to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast::<c_void>())));
        v
    };
    Ok(bytes)
}

pub fn dpapi_unprotect(blob: &[u8]) -> Result<Vec<u8>, u32> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: blob.len() as u32,
        pbData: blob.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input borrows blob without mutation and output receives a LocalAlloc plaintext buffer.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    // SAFETY: GetLastError has no preconditions and reads this thread's last-error slot.
    .map_err(|_| unsafe { GetLastError().0 })?;
    // PRIVACY: zeroize the DPAPI plaintext buffer before releasing it back to the heap.
    // SAFETY: CryptUnprotectData succeeded and allocated writable output.pbData of length output.cbData bytes, freed here via LocalFree.
    let bytes = unsafe {
        let slice = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let v = slice.to_vec();
        slice.zeroize();
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast::<c_void>())));
        v
    };
    Ok(bytes)
}

pub const NTE_BAD_KEYSET: i32 = 0x8009_0016_u32 as i32;
pub const NTE_DEVICE_NOT_READY: i32 = 0x8009_0030_u32 as i32;

pub const TPM_20_E_INITIALIZE: i32 = 0x8028_0100_u32 as i32;
pub const TPM_E_RETRY: i32 = 0x8028_0800_u32 as i32;
pub const TPM_E_DOING_SELFTEST: i32 = 0x8028_0802_u32 as i32;
pub const TPM_E_DEFEND_LOCK_RUNNING: i32 = 0x8028_0803_u32 as i32;
pub const TPM_20_E_CONTEXT_GAP: i32 = 0x8028_0901_u32 as i32;
pub const TPM_20_E_OBJECT_MEMORY: i32 = 0x8028_0902_u32 as i32;
pub const TPM_20_E_SESSION_MEMORY: i32 = 0x8028_0903_u32 as i32;
pub const TPM_20_E_MEMORY: i32 = 0x8028_0904_u32 as i32;
pub const TPM_20_E_YIELDED: i32 = 0x8028_0908_u32 as i32;
pub const TPM_20_E_TESTING: i32 = 0x8028_090A_u32 as i32;
pub const TPM_20_E_NV_RATE: i32 = 0x8028_0920_u32 as i32;
pub const TPM_20_E_LOCKOUT: i32 = 0x8028_0921_u32 as i32;
pub const TPM_20_E_RETRY: i32 = 0x8028_0922_u32 as i32;
pub const TBS_E_SERVICE_NOT_RUNNING: i32 = 0x8028_4008_u32 as i32;
pub const TBS_E_TOO_MANY_TBS_CONTEXTS: i32 = 0x8028_4009_u32 as i32;
pub const TBS_E_TOO_MANY_RESOURCES: i32 = 0x8028_400A_u32 as i32;
pub const TBS_E_SERVICE_START_PENDING: i32 = 0x8028_400B_u32 as i32;
pub const TBS_E_COMMAND_CANCELED: i32 = 0x8028_400D_u32 as i32;
pub const TBSIMP_E_SCHEDULER_NOT_RUNNING: i32 = 0x8029_020A_u32 as i32;
pub const TBSIMP_E_COMMAND_CANCELED: i32 = 0x8029_020B_u32 as i32;
pub const TBSIMP_E_NOT_ENOUGH_TPM_CONTEXTS: i32 = 0x8029_0210_u32 as i32;
pub const TBSIMP_E_TOO_MANY_TBS_CONTEXTS: i32 = 0x8029_0217_u32 as i32;
pub const TBSIMP_E_TOO_MANY_RESOURCES: i32 = 0x8029_0218_u32 as i32;
pub const TPM_E_PCP_DEVICE_NOT_READY: i32 = 0x8029_0401_u32 as i32;
pub const TPM_E_LOCKED_OUT: i32 = 0x8029_041B_u32 as i32;

pub const TPM_20_E_INTEGRITY: i32 = 0x8028_009F_u32 as i32;
pub const TPM_E_COMMAND_BLOCKED: i32 = 0x8028_0400_u32 as i32;
pub const TBS_E_TPM_NOT_FOUND: i32 = 0x8028_400F_u32 as i32;
pub const TBS_E_SERVICE_DISABLED: i32 = 0x8028_4010_u32 as i32;
pub const TPM_E_PCP_AUTHENTICATION_FAILED: i32 = 0x8029_0408_u32 as i32;
pub const TPM_E_PCP_VALIDATION_FAILED: i32 = 0x8029_040C_u32 as i32;
pub const TPM_E_PCP_WRONG_PARENT: i32 = 0x8029_040E_u32 as i32;

pub fn tpm_transient(hr: i32) -> bool {
    matches!(
        hr,
        NTE_DEVICE_NOT_READY
            | TPM_20_E_INITIALIZE
            | TPM_E_RETRY
            | TPM_E_DOING_SELFTEST
            | TPM_E_DEFEND_LOCK_RUNNING
            | TPM_20_E_CONTEXT_GAP
            | TPM_20_E_OBJECT_MEMORY
            | TPM_20_E_SESSION_MEMORY
            | TPM_20_E_MEMORY
            | TPM_20_E_YIELDED
            | TPM_20_E_TESTING
            | TPM_20_E_NV_RATE
            | TPM_20_E_LOCKOUT
            | TPM_20_E_RETRY
            | TBS_E_SERVICE_NOT_RUNNING
            | TBS_E_TOO_MANY_TBS_CONTEXTS
            | TBS_E_TOO_MANY_RESOURCES
            | TBS_E_SERVICE_START_PENDING
            | TBS_E_COMMAND_CANCELED
            | TBSIMP_E_SCHEDULER_NOT_RUNNING
            | TBSIMP_E_COMMAND_CANCELED
            | TBSIMP_E_NOT_ENOUGH_TPM_CONTEXTS
            | TBSIMP_E_TOO_MANY_TBS_CONTEXTS
            | TBSIMP_E_TOO_MANY_RESOURCES
            | TPM_E_PCP_DEVICE_NOT_READY
            | TPM_E_LOCKED_OUT
    )
}

struct OwnedProv(NCRYPT_PROV_HANDLE);
impl Drop for OwnedProv {
    fn drop(&mut self) {
        if self.0.0 != 0 {
            // SAFETY: OwnedProv exclusively owns this NCrypt provider handle and frees it once on drop.
            unsafe {
                let _ = NCryptFreeObject(self.0.into());
            }
        }
    }
}

struct OwnedKey {
    handle: NCRYPT_KEY_HANDLE,
    freed: bool,
}
impl Drop for OwnedKey {
    fn drop(&mut self) {
        if !self.freed && self.handle.0 != 0 {
            // SAFETY: OwnedKey exclusively owns this NCrypt key handle and frees it once unless NCryptDeleteKey already freed it.
            unsafe {
                let _ = NCryptFreeObject(self.handle.into());
            }
        }
    }
}

fn open_tpm_provider() -> Result<OwnedProv, i32> {
    let mut prov = NCRYPT_PROV_HANDLE::default();
    // SAFETY: prov is a valid stack out-pointer and MS_PLATFORM_CRYPTO_PROVIDER is a static wide constant.
    unsafe { NCryptOpenStorageProvider(&mut prov, MS_PLATFORM_CRYPTO_PROVIDER, 0) }
        .map_err(|e| e.code().0)?;
    Ok(OwnedProv(prov))
}

fn open_tpm_key(prov: NCRYPT_PROV_HANDLE, name: &str) -> Result<OwnedKey, i32> {
    let name_w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut key = NCRYPT_KEY_HANDLE::default();
    // SAFETY: prov is an open provider handle, name_w is NUL-terminated UTF-16, and key is wrapped in OwnedKey.
    unsafe {
        NCryptOpenKey(
            prov,
            &mut key,
            PCWSTR(name_w.as_ptr()),
            Default::default(),
            NCRYPT_FLAGS(0),
        )
    }
    .map_err(|e| e.code().0)?;
    Ok(OwnedKey {
        handle: key,
        freed: false,
    })
}

fn create_tpm_rsa2048_key(prov: NCRYPT_PROV_HANDLE, name: &str) -> Result<OwnedKey, i32> {
    let name_w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut key = NCRYPT_KEY_HANDLE::default();
    // SAFETY: prov is an open provider handle, name_w is NUL-terminated UTF-16, and key is wrapped in OwnedKey.
    unsafe {
        NCryptCreatePersistedKey(
            prov,
            &mut key,
            BCRYPT_RSA_ALGORITHM,
            PCWSTR(name_w.as_ptr()),
            Default::default(),
            NCRYPT_FLAGS(0),
        )
    }
    .map_err(|e| e.code().0)?;
    let owned = OwnedKey {
        handle: key,
        freed: false,
    };

    let len_bytes = 2048u32.to_le_bytes();
    // SAFETY: owned.handle is an unfinalized NCrypt key handle and len_bytes is a valid 4-byte DWORD property value.
    unsafe {
        NCryptSetProperty(
            owned.handle.into(),
            NCRYPT_LENGTH_PROPERTY,
            &len_bytes,
            NCRYPT_FLAGS(0),
        )
    }
    .map_err(|e| e.code().0)?;

    let usage_bytes = NCRYPT_ALLOW_DECRYPT_FLAG.to_le_bytes();
    // SAFETY: owned.handle is an unfinalized NCrypt key handle and usage_bytes is a valid 4-byte DWORD property value.
    unsafe {
        NCryptSetProperty(
            owned.handle.into(),
            NCRYPT_KEY_USAGE_PROPERTY,
            &usage_bytes,
            NCRYPT_FLAGS(0),
        )
    }
    .map_err(|e| e.code().0)?;

    // PRIVACY: mark the TPM key non-exportable (export policy 0) so the private key never leaves the TPM.
    let export_bytes = 0u32.to_le_bytes();
    // SAFETY: owned.handle is an unfinalized NCrypt key handle and export_bytes is a valid 4-byte DWORD property value.
    unsafe {
        NCryptSetProperty(
            owned.handle.into(),
            NCRYPT_EXPORT_POLICY_PROPERTY,
            &export_bytes,
            NCRYPT_FLAGS(0),
        )
    }
    .map_err(|e| e.code().0)?;

    // SAFETY: owned.handle is a valid unfinalized NCrypt key handle with all properties set.
    unsafe { NCryptFinalizeKey(owned.handle, NCRYPT_FLAGS(0)) }.map_err(|e| e.code().0)?;
    Ok(owned)
}

pub fn tpm_provider_available() -> bool {
    open_tpm_provider().is_ok()
}

pub fn tpm_key_exists(name: &str) -> Result<bool, i32> {
    let prov = open_tpm_provider()?;
    match open_tpm_key(prov.0, name) {
        Ok(_) => Ok(true),
        Err(hr) if hr == NTE_BAD_KEYSET => Ok(false),
        Err(hr) => Err(hr),
    }
}

pub fn tpm_ensure_key(name: &str) -> Result<(), i32> {
    let prov = open_tpm_provider()?;
    if open_tpm_key(prov.0, name).is_ok() {
        return Ok(());
    }
    let _ = create_tpm_rsa2048_key(prov.0, name)?;
    Ok(())
}

fn ncrypt_two_call(
    mut call: impl FnMut(Option<&mut [u8]>, &mut u32) -> windows::core::Result<()>,
) -> Result<Vec<u8>, i32> {
    let mut out_len = 0u32;
    call(None, &mut out_len).map_err(|e| e.code().0)?;
    let mut out = vec![0u8; out_len as usize];
    call(Some(&mut out), &mut out_len).map_err(|e| e.code().0)?;
    out.truncate(out_len as usize);
    Ok(out)
}

pub fn tpm_encrypt_oaep_sha1(name: &str, plain: &[u8]) -> Result<Vec<u8>, i32> {
    let prov = open_tpm_provider()?;
    let key = match open_tpm_key(prov.0, name) {
        Ok(k) => k,
        Err(_) => create_tpm_rsa2048_key(prov.0, name)?,
    };
    let padding = BCRYPT_OAEP_PADDING_INFO {
        pszAlgId: w!("SHA1"),
        pbLabel: std::ptr::null_mut(),
        cbLabel: 0,
    };
    // SAFETY: key.handle is a live TPM key, padding is a valid BCRYPT_OAEP_PADDING_INFO, and plain/out slices are valid for the call.
    ncrypt_two_call(|out, len| unsafe {
        NCryptEncrypt(
            key.handle,
            Some(plain),
            Some((&raw const padding).cast::<c_void>()),
            out,
            len,
            NCRYPT_PAD_OAEP_FLAG,
        )
    })
}

pub fn tpm_decrypt_oaep_sha1(name: &str, wrapped: &[u8]) -> Result<Vec<u8>, i32> {
    let prov = open_tpm_provider()?;
    let key = open_tpm_key(prov.0, name)?;
    let padding = BCRYPT_OAEP_PADDING_INFO {
        pszAlgId: w!("SHA1"),
        pbLabel: std::ptr::null_mut(),
        cbLabel: 0,
    };
    // SAFETY: key.handle is a live TPM key, padding is a valid BCRYPT_OAEP_PADDING_INFO, and wrapped/out slices are valid for the call.
    ncrypt_two_call(|out, len| unsafe {
        NCryptDecrypt(
            key.handle,
            Some(wrapped),
            Some((&raw const padding).cast::<c_void>()),
            out,
            len,
            NCRYPT_PAD_OAEP_FLAG,
        )
    })
}

pub fn tpm_delete_key(name: &str) -> Result<(), i32> {
    let prov = open_tpm_provider()?;
    let mut key = match open_tpm_key(prov.0, name) {
        Ok(k) => k,
        Err(hr) if hr == NTE_BAD_KEYSET => return Ok(()),
        Err(hr) => return Err(hr),
    };
    // SAFETY: key.handle is owned by key and key.freed is set immediately after deletion succeeds so Drop will not double-free.
    unsafe { NCryptDeleteKey(key.handle, 0) }.map_err(|e| e.code().0)?;
    key.freed = true;
    Ok(())
}

pub fn decompose(c: char) -> Vec<char> {
    let mut wide = [0u16; 2];
    let mut out = [0u16; 16];
    // SAFETY: both slices are live for the call, which writes at most out.len() units.
    let n = unsafe { FoldStringW(MAP_COMPOSITE, c.encode_utf16(&mut wide), Some(&mut out)) };
    char::decode_utf16(out[..n.max(0) as usize].iter().copied()).flatten().collect()
}

pub fn compatibility_form(s: &str) -> String {
    normal_form(s, NormalizationKC)
}

pub fn composed_form(s: &str) -> String {
    normal_form(s, NormalizationC)
}

fn normal_form(s: &str, form: NORM_FORM) -> String {
    let wide = zeroize::Zeroizing::new(s.encode_utf16().collect::<Vec<u16>>());
    let mut out = zeroize::Zeroizing::new(vec![0u16; wide.len() * 4 + 16]);
    // SAFETY: both slices are live for the call, which writes at most out.len() units.
    let n = unsafe { NormalizeString(form, &wide, Some(&mut out)) };
    if n <= 0 {
        return s.to_string();
    }
    String::from_utf16_lossy(&out[..n as usize])
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    crate::crypto::secure_key::hmac_sha256(key, &[data])
}

pub const SECURITY_MANDATORY_MEDIUM_RID: i32 = 0x2000;

pub fn free_disk_bytes(dir: &Path) -> Option<i64> {
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: path is NUL-terminated UTF-16 alive for the call, free is a writable u64, and Win32 keeps neither pointer.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free.min(i64::MAX as u64) as i64)
}

pub fn on_network(path: &Path) -> bool {
    const DRIVE_REMOTE: u32 = 4;
    let s = path.to_string_lossy().replace('/', "\\");
    if s.starts_with(r"\\") {
        return !s.starts_with(r"\\?\") && !s.starts_with(r"\\.\") || s.to_ascii_lowercase().starts_with(r"\\?\unc\");
    }
    if s.as_bytes().get(1) != Some(&b':') {
        return false;
    }
    let root: Vec<u16> = format!("{}\\", &s[..2]).encode_utf16().chain(Some(0)).collect();
    // SAFETY: root is NUL-terminated UTF-16 alive for the call.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

pub struct BackgroundThread(bool);

impl BackgroundThread {
    pub fn begin() -> Self {
        // SAFETY: GetCurrentThread returns a pseudo handle that is always valid for this thread.
        Self(unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }.is_ok())
    }
}

impl Drop for BackgroundThread {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: the same thread that entered background mode leaves it.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
        }
    }
}

pub fn free_memory_bytes() -> Option<u64> {
    use windows::Win32::System::SystemInformation::MEMORYSTATUSEX;
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: m is a writable MEMORYSTATUSEX with its length set, alive for the call.
    unsafe { windows::Win32::System::SystemInformation::GlobalMemoryStatusEx(&mut m) }.ok()?;
    Some(m.ullAvailPhys)
}

pub fn local_volume_serial(path: &Path) -> Option<u32> {
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut root = vec![0u16; wide.len().max(261)];
    let mut serial = 0u32;
    // SAFETY: wide and root are NUL-terminated UTF-16 buffers alive for the calls, serial is a valid writable u32.
    unsafe {
        GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut root).ok()?;
        let root = PCWSTR(root.as_ptr());
        if !matches!(GetDriveTypeW(root), DRIVE_REMOVABLE | DRIVE_FIXED) {
            return None;
        }
        GetVolumeInformationW(root, None, Some(&mut serial), None, None, None).ok()?;
    }
    Some(serial)
}

pub fn tick_count64() -> i64 {
    // SAFETY: GetTickCount64 has no preconditions and returns monotonic milliseconds.
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() as i64 }
}

pub fn current_process_id() -> u32 {
    // SAFETY: GetCurrentProcessId has no preconditions and returns a plain u32 PID.
    unsafe { windows::Win32::System::Threading::GetCurrentProcessId() }
}

pub fn process_id_to_session_id(pid: u32) -> Option<u32> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ProcessIdToSessionId(dwProcessId: u32, pSessionId: *mut u32) -> i32;
    }
    let mut session = 0u32;
    // SAFETY: session is a valid writable stack u32 out-pointer.
    let ok = unsafe { ProcessIdToSessionId(pid, &mut session) };
    if ok != 0 { Some(session) } else { None }
}

pub fn mutex_exists(name: &str) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED};
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_ACCESS_RIGHTS};

    const SYNCHRONIZE_ACCESS: SYNCHRONIZATION_ACCESS_RIGHTS =
        SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000);
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: wide is NUL-terminated UTF-16; any returned mutex handle is closed immediately below.
    match unsafe { OpenMutexW(SYNCHRONIZE_ACCESS, false, PCWSTR(wide.as_ptr())) } {
        Ok(h) => {
            // SAFETY: h was opened by OpenMutexW above and is closed once here.
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}
