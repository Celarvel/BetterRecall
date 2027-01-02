// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Read-only Windows implementation of [`SystemProvider`] requiring no elevation.

use std::collections::HashSet;
use std::ffi::{OsString, c_void};
use std::fmt::Write as _;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows::Win32::Foundation::{
    CloseHandle, E_ACCESSDENIED, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA,
    ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, GENERIC_READ, HANDLE, HLOCAL, HWND,
    LocalFree, RPC_E_CHANGED_MODE, S_FALSE, S_OK, VARIANT_TRUE, WIN32_ERROR,
};
use windows::Win32::NetworkManagement::NetManagement::{
    FILTER_NORMAL_ACCOUNT, LOCALGROUP_MEMBERS_INFO_1, MAX_PREFERRED_LENGTH, NERR_Success,
    NetApiBufferFree, NetLocalGroupGetMembers, NetUserEnum, NetUserGetInfo, UF_ACCOUNTDISABLE,
    UF_PASSWD_NOTREQD, USER_INFO_1, USER_INFO_20, USER_PRIV_ADMIN,
};
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, NET_FW_PROFILE2_DOMAIN, NET_FW_PROFILE2_PRIVATE, NET_FW_PROFILE2_PUBLIC,
    NetFwPolicy2,
};
use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::Cryptography::Catalog::{
    CATALOG_INFO, CryptCATAdminAcquireContext, CryptCATAdminAcquireContext2,
    CryptCATAdminCalcHashFromFileHandle, CryptCATAdminCalcHashFromFileHandle2,
    CryptCATAdminEnumCatalogFromHash, CryptCATAdminReleaseCatalogContext,
    CryptCATAdminReleaseContext, CryptCATCatalogInfoFromContext,
};
use windows::Win32::Security::Cryptography::{
    CERT_CHAIN_POLICY_MICROSOFT_ROOT, CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_STATUS,
    CERT_CONTEXT, CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW,
    CertVerifyCertificateChainPolicy,
};
use windows::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_CATALOG_INFO, WINTRUST_DATA, WINTRUST_DATA_0,
    WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_CATALOG, WTD_CHOICE_FILE,
    WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    WTD_UICONTEXT_EXECUTE, WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain,
    WTHelperProvDataFromStateData, WinVerifyTrust,
};
use windows::Win32::Security::{
    AccessCheck, CreateRestrictedToken, CreateWellKnownSid, DACL_SECURITY_INFORMATION,
    DISABLE_MAX_PRIVILEGE, DuplicateToken, GENERIC_MAPPING, SECURITY_MAX_SID_SIZE,
    SID_AND_ATTRIBUTES,
    GROUP_SECURITY_INFORMATION, LookupAccountSidW, MapGenericMask, OWNER_SECURITY_INFORMATION,
    PRIVILEGE_SET, PSECURITY_DESCRIPTOR, PSID, SID_NAME_USE, SecurityImpersonation, SidTypeUser,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY, WELL_KNOWN_SID_TYPE,
    WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ADD_FILE, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_EXECUTE,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_DATA, GetFileVersionInfoSizeW, GetFileVersionInfoW, OPEN_EXISTING, VerQueryValueW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ,
    REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::SystemInformation::{
    FIRMWARE_TYPE, FirmwareTypeBios, FirmwareTypeUefi, GetFirmwareType, GetSystemDirectoryW,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ITaskFolder, ITaskService, TASK_ACTION_EXEC, TASK_ENUM_HIDDEN, TaskScheduler,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::UpdateAgent::{
    IUpdateSession, UpdateSession, orcSucceeded, orcSucceededWithErrors, uoInstallation,
};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_E_ACCESS_DENIED, WBEM_E_INVALID_NAMESPACE,
    WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE, WbemLocator,
};
use windows::core::{BOOL, BSTR, Interface, PCWSTR, PWSTR, w};

use crate::model::DateYmd;
use crate::provider::{
    DefenderStatus, FirewallProfiles, FirmwareKind, LocalAccount, OsVersionInfo, ProviderError,
    ScheduledTaskEntry, ServiceEntry, SigState, SystemProvider, WmiConsumer,
};

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsProvider;

impl WindowsProvider {
    pub const fn new() -> Self {
        Self
    }
}

const OLE_TO_UNIX_DAYS: i64 = 25_569;

const MAX_TASK_FOLDER_DEPTH: usize = 32;

const WUA_HISTORY_PAGE: i32 = 50;
const MAX_WUA_HISTORY_SCAN: i32 = 4000;

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Result<Self, ProviderError> {
        // SAFETY: CoInitializeEx takes no pointers and initializes COM in MTA mode on this thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(ProviderError::Unavailable(format!(
                "CoInitializeEx failed (0x{:08x})",
                hr.0 as u32
            )))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: should_uninit is true only when CoInitializeEx succeeded on this thread, balancing the refcount once.
            unsafe { CoUninitialize() };
        }
    }
}

pub(crate) struct OwnedHkey(pub(crate) HKEY);

impl Drop for OwnedHkey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: self.0 is an owned open registry key handle, checked non-invalid above and closed once on drop.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: self.0 is an owned Win32 kernel handle, checked non-invalid above and closed once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct OwnedNetBuf(*mut u8);

impl Drop for OwnedNetBuf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: self.0 was allocated by a NetApi32 call, checked non-null above, and freed once on drop.
            unsafe {
                let _ = NetApiBufferFree(Some(self.0.cast::<c_void>()));
            }
        }
    }
}

struct OwnedSecurityDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: self.0.0 was allocated by GetNamedSecurityInfoW, checked non-null above, and freed once with LocalFree.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

struct OwnedCatAdmin(isize);

impl Drop for OwnedCatAdmin {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: self.0 is a non-zero catalog admin handle from CryptCATAdminAcquireContext(2), released once on drop.
            unsafe {
                let _ = CryptCATAdminReleaseContext(self.0, 0);
            }
        }
    }
}

struct OwnedCatInfo {
    admin: isize,
    info: isize,
}

impl Drop for OwnedCatInfo {
    fn drop(&mut self) {
        if self.admin != 0 && self.info != 0 {
            // SAFETY: admin and info are valid non-zero handles from CryptCATAdminEnumCatalogFromHash, released before admin drops.
            unsafe {
                let _ = CryptCATAdminReleaseCatalogContext(self.admin, self.info, 0);
            }
        }
    }
}

pub(crate) fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn path_to_wide_z(p: &Path) -> Vec<u16> {
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn pwstr_to_string(ptr: PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: ptr is non-null and points to a NUL-terminated UTF-16 string owned by a live NetApi32 buffer.
    unsafe {
        let mut len = 0usize;
        while *ptr.0.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr.0, len))
    }
}

fn map_win32_err(ctx: &str, err: WIN32_ERROR) -> ProviderError {
    if err == ERROR_ACCESS_DENIED {
        ProviderError::AccessDenied(format!("{ctx}: error {}", err.0))
    } else {
        ProviderError::Io(format!("{ctx}: error {}", err.0))
    }
}

fn map_com_err(ctx: &str, err: &windows::core::Error) -> ProviderError {
    let code = err.code();
    if code == E_ACCESSDENIED || code.0 == WBEM_E_ACCESS_DENIED.0 {
        ProviderError::AccessDenied(format!("{ctx}: access denied (0x{:08x})", code.0 as u32))
    } else {
        ProviderError::Unavailable(format!("{ctx}: 0x{:08x}", code.0 as u32))
    }
}

fn open_hklm_64(subkey: &str) -> Result<Option<OwnedHkey>, ProviderError> {
    let key_w = to_wide_z(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: key_w is a NUL-terminated UTF-16 subkey path alive across the call and hkey is a valid out-pointer.
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key_w.as_ptr()),
            Some(0),
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        )
    };
    if err == ERROR_SUCCESS {
        Ok(Some(OwnedHkey(hkey)))
    } else if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        Ok(None)
    } else {
        Err(map_win32_err(&format!("HKLM\\{subkey}"), err))
    }
}

fn decode_utf16le_z(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        units.push(u16::from_le_bytes(*pair));
    }
    while units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16_lossy(&units)
}

fn decode_multi_sz(bytes: &[u8]) -> Vec<String> {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        units.push(u16::from_le_bytes(*pair));
    }
    let mut out = Vec::new();
    for slice in units.split(|&c| c == 0) {
        if !slice.is_empty() {
            out.push(String::from_utf16_lossy(slice));
        }
    }
    out
}

pub(crate) fn query_reg_raw(
    hkey: HKEY,
    value: &str,
    ctx: &str,
) -> Result<Option<(REG_VALUE_TYPE, Vec<u8>)>, ProviderError> {
    let val_w = to_wide_z(value);
    let mut val_type = REG_VALUE_TYPE::default();
    let mut len = 0u32;
    // SAFETY: hkey is open, val_w is NUL-terminated UTF-16, and val_type and len are valid out-pointers.
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            None,
            Some(&mut len),
        )
    };
    if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if err != ERROR_SUCCESS {
        return Err(map_win32_err(ctx, err));
    }
    let mut buf = vec![0u8; len as usize];
    let mut read_len = len;
    // SAFETY: hkey is open, val_w is NUL-terminated UTF-16, and buf has read_len writable bytes.
    let err2 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr()),
            Some(&mut read_len),
        )
    };
    if err2 == ERROR_FILE_NOT_FOUND || err2 == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if err2 != ERROR_SUCCESS {
        return Err(map_win32_err(ctx, err2));
    }
    buf.truncate(read_len as usize);
    Ok(Some((val_type, buf)))
}

fn cert_simple_name(cert: *const CERT_CONTEXT) -> String {
    if cert.is_null() {
        return String::new();
    }
    // SAFETY: cert is non-null and points to a valid CERT_CONTEXT owned by the open WinVerifyTrust state.
    let len = unsafe {
        CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, None)
    };
    if len <= 1 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: cert is valid and buf is sized to len UTF-16 code units as returned by the query above.
    let written = unsafe {
        CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut buf))
    };
    if written <= 1 {
        return String::new();
    }
    let end = (written as usize).min(buf.len()).saturating_sub(1);
    String::from_utf16_lossy(&buf[..end])
}

fn classify_verified_signer(state_data: HANDLE) -> SigState {
    if state_data.is_invalid() {
        return SigState::Unsigned;
    }
    // SAFETY: state_data is a valid handle produced by a successful WinVerifyTrust(WTD_STATEACTION_VERIFY) call.
    let prov_data = unsafe { WTHelperProvDataFromStateData(state_data) };
    if prov_data.is_null() {
        return SigState::Unsigned;
    }
    // SAFETY: prov_data is a non-null CRYPT_PROVIDER_DATA pointer valid until WTD_STATEACTION_CLOSE.
    let signer = unsafe { WTHelperGetProvSignerFromChain(prov_data, 0, false, 0) };
    if signer.is_null() {
        return SigState::Unsigned;
    }
    // SAFETY: signer is non-null and points to a valid CRYPT_PROVIDER_SGNR inside prov_data.
    let chain_len = unsafe { (*signer).csCertChain };
    if chain_len == 0 {
        return SigState::Unsigned;
    }
    // SAFETY: signer is valid and csCertChain > 0 so certificate index 0 exists in the chain.
    let leaf = unsafe { WTHelperGetProvCertFromChain(signer, 0) };
    let leaf_name = if !leaf.is_null() {
        // SAFETY: leaf is checked non-null and points to a valid CRYPT_PROVIDER_CERT inside prov_data.
        cert_simple_name(unsafe { (*leaf).pCert })
    } else {
        String::new()
    };
    // SAFETY: signer is non-null and valid for the lifetime of state_data.
    let chain = unsafe { (*signer).pChainContext };
    let root_is_ms = !chain.is_null() && {
        let para = CERT_CHAIN_POLICY_PARA {
            cbSize: std::mem::size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
            ..Default::default()
        };
        let mut status = CERT_CHAIN_POLICY_STATUS {
            cbSize: std::mem::size_of::<CERT_CHAIN_POLICY_STATUS>() as u32,
            ..Default::default()
        };
        // SAFETY: chain is non-null and valid inside state_data; para and status have matching cbSize.
        let ok = unsafe {
            CertVerifyCertificateChainPolicy(
                CERT_CHAIN_POLICY_MICROSOFT_ROOT,
                chain,
                &para,
                &mut status,
            )
        };
        ok.as_bool() && status.dwError == 0
    };
    signer_state(leaf_name, root_is_ms)
}

fn signer_state(leaf_name: String, root_is_ms_product: bool) -> SigState {
    let leaf_lower = leaf_name.to_ascii_lowercase();
    let leaf_is_ms =
        leaf_lower.contains("microsoft corporation") || leaf_lower.contains("microsoft windows");
    if leaf_is_ms && root_is_ms_product {
        SigState::MicrosoftSigned
    } else if !leaf_name.is_empty() {
        SigState::OtherSigned(leaf_name)
    } else {
        SigState::Unsigned
    }
}

fn run_wintrust_verify(wt_data: &mut WINTRUST_DATA) -> Option<SigState> {
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: action is a valid GUID and wt_data has cbStruct set with pointers valid for this call.
    let status = unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut action,
            (wt_data as *mut WINTRUST_DATA).cast::<c_void>(),
        )
    };
    let result = if status == 0 {
        Some(classify_verified_signer(wt_data.hWVTStateData))
    } else {
        None
    };

    wt_data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: releases the state handle allocated by the WTD_STATEACTION_VERIFY call above.
    let _ = unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut action,
            (wt_data as *mut WINTRUST_DATA).cast::<c_void>(),
        )
    };
    result
}

fn verify_embedded_signature(path_w: &[u16]) -> Option<SigState> {
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path_w.as_ptr()),
        hFile: HANDLE::default(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut wt_data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &mut file_info,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        dwUIContext: WTD_UICONTEXT_EXECUTE,
        ..Default::default()
    };
    run_wintrust_verify(&mut wt_data)
}

fn open_read_handle(path_w: &[u16]) -> Result<OwnedHandle, WIN32_ERROR> {
    // SAFETY: path_w is a NUL-terminated UTF-16 path alive across the call.
    let res = unsafe {
        CreateFileW(
            PCWSTR(path_w.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    match res {
        Ok(h) => Ok(OwnedHandle(h)),
        Err(e) => {
            let code = (e.code().0 as u32) & 0xFFFF;
            Err(WIN32_ERROR(code))
        }
    }
}

fn verify_catalog_signature(path_w: &[u16], use_sha256: bool) -> Option<SigState> {
    let file_handle = open_read_handle(path_w).ok()?;
    let mut hcatadmin = 0isize;
    let acquired = if use_sha256 {
        // SAFETY: hcatadmin is a valid out-pointer and the algorithm string is a static NUL-terminated literal.
        unsafe { CryptCATAdminAcquireContext2(&mut hcatadmin, None, w!("SHA256"), None, None) }
            .is_ok()
    } else {
        // SAFETY: hcatadmin is a valid out-pointer and optional subsystem parameters are null.
        unsafe { CryptCATAdminAcquireContext(&mut hcatadmin, None, None) }.is_ok()
    };
    if !acquired {
        return None;
    }
    let _admin_guard = OwnedCatAdmin(hcatadmin);

    let mut hash_len = 0u32;
    let sized = if use_sha256 {
        // SAFETY: hcatadmin and file_handle.0 are valid open handles; passing None queries required hash_len.
        unsafe {
            CryptCATAdminCalcHashFromFileHandle2(
                hcatadmin,
                file_handle.0,
                &mut hash_len,
                None,
                None,
            )
        }
        .is_ok()
    } else {
        // SAFETY: file_handle.0 is a valid open file handle; passing None queries required hash_len.
        let _ = unsafe {
            CryptCATAdminCalcHashFromFileHandle(file_handle.0, &mut hash_len, None, None)
        };
        hash_len > 0
    };
    if !sized || hash_len == 0 {
        return None;
    }

    let mut hash = vec![0u8; hash_len as usize];
    let hashed = if use_sha256 {
        // SAFETY: hcatadmin and file_handle.0 are open and hash has hash_len writable bytes.
        unsafe {
            CryptCATAdminCalcHashFromFileHandle2(
                hcatadmin,
                file_handle.0,
                &mut hash_len,
                Some(hash.as_mut_ptr()),
                None,
            )
        }
        .is_ok()
    } else {
        // SAFETY: file_handle.0 is open and hash has hash_len writable bytes.
        unsafe {
            CryptCATAdminCalcHashFromFileHandle(
                file_handle.0,
                &mut hash_len,
                Some(hash.as_mut_ptr()),
                None,
            )
        }
        .as_bool()
    };
    if !hashed {
        return None;
    }
    hash.truncate(hash_len as usize);

    // SAFETY: hcatadmin is an open catalog admin handle and hash is a valid byte slice of the file digest.
    let hcatinfo = unsafe { CryptCATAdminEnumCatalogFromHash(hcatadmin, &hash, None, None) };
    if hcatinfo == 0 {
        return None;
    }
    let _info_guard = OwnedCatInfo {
        admin: hcatadmin,
        info: hcatinfo,
    };

    let mut cat_info = CATALOG_INFO {
        cbStruct: std::mem::size_of::<CATALOG_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: hcatinfo is a valid catalog context handle and cat_info.cbStruct matches sizeof(CATALOG_INFO).
    if unsafe { CryptCATCatalogInfoFromContext(hcatinfo, &mut cat_info, 0) }.is_err() {
        return None;
    }

    let mut member_tag = String::with_capacity(hash.len() * 2);
    for b in &hash {
        let _ = write!(&mut member_tag, "{b:02X}");
    }
    let member_tag_w = to_wide_z(&member_tag);

    let mut cat_wt = WINTRUST_CATALOG_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_CATALOG_INFO>() as u32,
        dwCatalogVersion: 0,
        pcwszCatalogFilePath: PCWSTR(cat_info.wszCatalogFile.as_ptr()),
        pcwszMemberTag: PCWSTR(member_tag_w.as_ptr()),
        pcwszMemberFilePath: PCWSTR(path_w.as_ptr()),
        hMemberFile: file_handle.0,
        pbCalculatedFileHash: hash.as_mut_ptr(),
        cbCalculatedFileHash: hash.len() as u32,
        pcCatalogContext: std::ptr::null_mut(),
        hCatAdmin: hcatadmin,
    };
    let mut wt_data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_CATALOG,
        Anonymous: WINTRUST_DATA_0 {
            pCatalog: &mut cat_wt,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        dwUIContext: WTD_UICONTEXT_EXECUTE,
        ..Default::default()
    };
    run_wintrust_verify(&mut wt_data)
}

fn localized_account_name(kind: WELL_KNOWN_SID_TYPE) -> Option<(String, String)> {
    let mut sid_len = 68u32;
    let mut sid_buf = vec![0u8; sid_len as usize];
    // SAFETY: sid_buf is writable with sid_len bytes and sid_len is a valid in/out size pointer.
    unsafe {
        CreateWellKnownSid(
            kind,
            None,
            Some(PSID(sid_buf.as_mut_ptr().cast::<c_void>())),
            &mut sid_len,
        )
    }
    .ok()?;
    let psid = PSID(sid_buf.as_mut_ptr().cast::<c_void>());
    let mut name_len = 0u32;
    let mut dom_len = 0u32;
    let mut use_kind = SID_NAME_USE::default();
    // SAFETY: psid points to the valid SID in sid_buf and all out-pointers are valid stack locals.
    let _ = unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            psid,
            None,
            &mut name_len,
            None,
            &mut dom_len,
            &mut use_kind,
        )
    };
    if name_len == 0 {
        return None;
    }
    let mut name_buf = vec![0u16; name_len as usize];
    let mut dom_buf = vec![0u16; dom_len.max(1) as usize];
    // SAFETY: psid is valid in sid_buf and name_buf and dom_buf hold at least name_len and dom_len UTF-16 units.
    unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            psid,
            Some(PWSTR(name_buf.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(dom_buf.as_mut_ptr())),
            &mut dom_len,
            &mut use_kind,
        )
    }
    .ok()?;
    Some((
        String::from_utf16_lossy(&name_buf[..name_len as usize]),
        String::from_utf16_lossy(&dom_buf[..dom_len as usize]),
    ))
}

fn local_admin_usernames() -> Option<HashSet<String>> {
    let (group_name, _) = localized_account_name(WinBuiltinAdministratorsSid)?;
    let group_w = to_wide_z(&group_name);
    let mut buf: *mut u8 = std::ptr::null_mut();
    let mut entries_read = 0u32;
    let mut total_entries = 0u32;
    // SAFETY: group_w is NUL-terminated UTF-16 alive across the call and buf, entries_read, and total_entries are valid out-pointers.
    let status = unsafe {
        NetLocalGroupGetMembers(
            PCWSTR::null(),
            PCWSTR(group_w.as_ptr()),
            1,
            &mut buf,
            MAX_PREFERRED_LENGTH,
            &mut entries_read,
            &mut total_entries,
            None,
        )
    };
    let _guard = OwnedNetBuf(buf);
    if status != NERR_Success && status != ERROR_MORE_DATA.0 {
        return None;
    }
    let mut set = HashSet::new();
    if !buf.is_null() && entries_read > 0 {
        // SAFETY: NetLocalGroupGetMembers level 1 succeeded with non-null buf containing entries_read LOCALGROUP_MEMBERS_INFO_1 elements, alive under _guard.
        let entries = unsafe {
            std::slice::from_raw_parts(
                buf.cast::<LOCALGROUP_MEMBERS_INFO_1>(),
                entries_read as usize,
            )
        };
        for entry in entries {
            if entry.lgrmi1_sidusage == SidTypeUser {
                set.insert(pwstr_to_string(entry.lgrmi1_name).to_ascii_lowercase());
            }
        }
    }
    Some(set)
}

fn is_user_priv_admin(username: &str) -> bool {
    let user_w = to_wide_z(username);
    let mut buf: *mut u8 = std::ptr::null_mut();
    // SAFETY: user_w is NUL-terminated UTF-16 alive across the call and buf is a valid out-pointer.
    let status = unsafe { NetUserGetInfo(PCWSTR::null(), PCWSTR(user_w.as_ptr()), 1, &mut buf) };
    let _guard = OwnedNetBuf(buf);
    if status != NERR_Success || buf.is_null() {
        return false;
    }
    // SAFETY: NetUserGetInfo level 1 succeeded with non-null aligned USER_INFO_1 buffer alive under _guard.
    let info = unsafe { &*buf.cast::<USER_INFO_1>() };
    info.usri1_priv == USER_PRIV_ADMIN
}

fn is_system_principal(principal: &str) -> bool {
    static LOCAL_NAME: OnceLock<Option<(String, String)>> = OnceLock::new();
    let local = LOCAL_NAME.get_or_init(|| {
        localized_account_name(WinLocalSystemSid).map(|(name, domain)| (name.to_lowercase(), domain.to_lowercase()))
    });
    is_system_name(principal, local.as_ref())
}

fn is_system_name(principal: &str, local: Option<&(String, String)>) -> bool {
    let p = principal.trim().to_lowercase();
    let is_local = local.is_some_and(|(name, domain)| match p.rsplit_once('\\') {
        Some((d, n)) => d == domain && n == name,
        None => p == *name,
    });
    p == "system"
        || p == r"nt authority\system"
        || p == "localsystem"
        || p == r"nt authority\localsystem"
        || p == "s-1-5-18"
        || is_local
}

fn walk_task_folder(
    folder: &ITaskFolder,
    depth: usize,
    out: &mut Vec<ScheduledTaskEntry>,
) {
    if depth > MAX_TASK_FOLDER_DEPTH {
        return;
    }

    // SAFETY: COM is initialized on this thread by the caller, and folder and tasks are valid Task Scheduler COM interfaces.
    if let Ok(tasks) = unsafe { folder.GetTasks(TASK_ENUM_HIDDEN.0) }
        // SAFETY: same live objects and thread as the call above.
        && let Ok(count) = unsafe { tasks.Count() }
    {
        for idx in 1..=count {
            // SAFETY: tasks is a valid IRegisteredTaskCollection and idx is a 1-based index within 1..=count.
            let Ok(task) = (unsafe { tasks.get_Item(&VARIANT::from(idx)) }) else {
                continue;
            };
            // SAFETY: task is a valid COM interface returned by get_Item on this COM-initialized thread.
            let enabled = unsafe { task.Enabled() }
                .map(|b| b == VARIANT_TRUE)
                .unwrap_or(false);
            // SAFETY: task is a valid COM interface returning an owned BSTR.
            let task_path = unsafe { task.Path() }
                .map(|b| b.to_string())
                .unwrap_or_default();
            // SAFETY: task is a valid COM interface returning an owned ITaskDefinition.
            let Ok(def) = (unsafe { task.Definition() }) else {
                continue;
            };
            // SAFETY: def is a valid ITaskDefinition COM interface on this thread.
            let Ok(principal) = (unsafe { def.Principal() }) else {
                continue;
            };
            let mut user_id = BSTR::new();
            // SAFETY: principal is a valid IPrincipal interface and user_id is a valid BSTR out-pointer.
            if unsafe { principal.UserId(&mut user_id) }.is_err() {
                continue;
            }
            let principal_str = user_id.to_string();
            if !is_system_principal(&principal_str) {
                continue;
            }
            // SAFETY: def is a valid ITaskDefinition interface returning an owned IActionCollection.
            let Ok(actions) = (unsafe { def.Actions() }) else {
                continue;
            };
            let mut action_count = 0i32;
            // SAFETY: actions is a valid IActionCollection interface and action_count is a valid out-pointer.
            if unsafe { actions.Count(&mut action_count) }.is_err() {
                continue;
            }
            for a_idx in 1..=action_count {
                // SAFETY: actions is valid and a_idx is a 1-based index within 1..=action_count.
                let Ok(action) = (unsafe { actions.get_Item(a_idx) }) else {
                    continue;
                };
                let mut atype = windows::Win32::System::TaskScheduler::TASK_ACTION_TYPE::default();
                // SAFETY: action is a valid IAction interface and atype is a valid out-pointer.
                if unsafe { action.Type(&mut atype) }.is_err() || atype != TASK_ACTION_EXEC {
                    continue;
                }
                let Ok(exec) = action.cast::<IExecAction>() else {
                    continue;
                };
                let mut cmd_bstr = BSTR::new();
                let mut args_bstr = BSTR::new();
                // SAFETY: exec is a valid IExecAction interface and cmd_bstr is a valid BSTR out-pointer.
                let _ = unsafe { exec.Path(&mut cmd_bstr) };
                // SAFETY: exec is a valid IExecAction interface and args_bstr is a valid BSTR out-pointer.
                let _ = unsafe { exec.Arguments(&mut args_bstr) };
                out.push(ScheduledTaskEntry {
                    path: task_path.clone(),
                    principal: principal_str.clone(),
                    command: cmd_bstr.to_string(),
                    arguments: args_bstr.to_string(),
                    enabled,
                });
            }
        }
    }

    // SAFETY: folder and subfolders are valid Task Scheduler COM interfaces on this COM-initialized thread.
    if let Ok(subfolders) = unsafe { folder.GetFolders(0) }
        // SAFETY: same live objects and thread as the call above.
        && let Ok(count) = unsafe { subfolders.Count() }
    {
        for idx in 1..=count {
            // SAFETY: subfolders is a valid ITaskFolderCollection and idx is within 1..=count.
            if let Ok(sub) = unsafe { subfolders.get_Item(&VARIANT::from(idx)) } {
                walk_task_folder(&sub, depth + 1, out);
            }
        }
    }
}

fn connect_wmi(namespace: &str) -> Result<IWbemServices, ProviderError> {
    // SAFETY: COM is initialized on this thread by the caller and WbemLocator is an in-proc COM class.
    let locator: IWbemLocator =
        unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| map_com_err("WbemLocator", &e))?;
    // SAFETY: locator is a valid IWbemLocator interface and all BSTR arguments are valid for the call.
    let services = unsafe {
        locator.ConnectServer(
            &BSTR::from(namespace),
            &BSTR::new(),
            &BSTR::new(),
            &BSTR::new(),
            0,
            &BSTR::new(),
            None,
        )
    }
    .map_err(|e| map_com_err(namespace, &e))?;

    // SAFETY: services is a valid WMI COM proxy and all security parameters are valid constants or null.
    unsafe {
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
    }
    .map_err(|e| map_com_err("CoSetProxyBlanket", &e))?;

    Ok(services)
}

fn wmi_get_string(obj: &IWbemClassObject, name: PCWSTR) -> String {
    let mut val = VARIANT::default();
    // SAFETY: obj is a valid IWbemClassObject, name is a NUL-terminated UTF-16 literal, and val is a valid VARIANT out-pointer.
    if unsafe { obj.Get(name, 0, &mut val, None, None) }.is_err() {
        return String::new();
    }
    if val.vt() == VT_BSTR {
        // SAFETY: val.vt() was checked equal to VT_BSTR, so the bstrVal union variant is active and valid.
        unsafe { val.Anonymous.Anonymous.Anonymous.bstrVal.to_string() }
    } else {
        String::new()
    }
}

fn wmi_get_bool(obj: &IWbemClassObject, name: PCWSTR) -> Option<bool> {
    let mut val = VARIANT::default();
    // SAFETY: obj is a valid IWbemClassObject, name is a NUL-terminated UTF-16 literal, and val is a valid VARIANT out-pointer.
    if unsafe { obj.Get(name, 0, &mut val, None, None) }.is_err() {
        return None;
    }
    bool::try_from(&val).ok()
}

fn wmi_get_u32(obj: &IWbemClassObject, name: PCWSTR) -> Option<u32> {
    let mut val = VARIANT::default();
    // SAFETY: obj is a valid IWbemClassObject, name is a NUL-terminated UTF-16 literal, and val is a valid VARIANT out-pointer.
    if unsafe { obj.Get(name, 0, &mut val, None, None) }.is_err() {
        return None;
    }
    u32::try_from(&val)
        .ok()
        .or_else(|| i32::try_from(&val).ok().map(|v| v as u32))
}

fn security_center_defender_is_active() -> Option<bool> {
    let services = connect_wmi(r"ROOT\SecurityCenter2").ok()?;
    // SAFETY: services is a valid IWbemServices interface with proxy blanket set and the WQL BSTRs are valid.
    let enumerator = unsafe {
        services.ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from("SELECT displayName, productState FROM AntiVirusProduct"),
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )
    }
    .ok()?;

    let mut defender_enabled = false;
    let mut third_party_enabled = false;
    loop {
        let mut objs = [None];
        let mut returned = 0u32;
        // SAFETY: enumerator is a valid IEnumWbemClassObject and objs and returned are valid out-pointers for 1 element.
        let hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned) };
        if hr.is_err() || returned == 0 {
            break;
        }
        if let Some(obj) = objs[0].take() {
            let name = wmi_get_string(&obj, w!("displayName")).to_ascii_lowercase();
            let state = wmi_get_u32(&obj, w!("productState")).unwrap_or(0);
            let enabled = ((state >> 12) & 0xF) == 0x1;
            let is_defender =
                name.contains("windows defender") || name.contains("microsoft defender");
            if is_defender && enabled {
                defender_enabled = true;
            } else if !is_defender && enabled {
                third_party_enabled = true;
            }
        }
    }

    if third_party_enabled && !defender_enabled {
        Some(false)
    } else {
        Some(true)
    }
}

fn read_text_lossy(path: &Path) -> std::io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
}

fn is_windows_update_title(title: &str) -> bool {
    let store_app = title.split_once('-').is_some_and(|(id, _)| {
        id.len() == 12 && id.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    });
    !store_app && !title.contains("KB2267602") && !title.contains("KB4052623")
}

fn ole_date_to_ymd(ole_date: f64) -> Option<DateYmd> {
    if !ole_date.is_finite() || ole_date < 1.0 {
        return None;
    }
    let unix_days = (ole_date.floor() as i64) - OLE_TO_UNIX_DAYS;
    Some(DateYmd::from_unix_days(unix_days))
}

impl SystemProvider for WindowsProvider {
    fn reg_read_string(&self, subkey: &str, value: &str) -> Result<Option<String>, ProviderError> {
        let Some(hkey) = open_hklm_64(subkey)? else {
            return Ok(None);
        };
        let Some((vtype, bytes)) = query_reg_raw(hkey.0, value, subkey)? else {
            return Ok(None);
        };
        if vtype == REG_SZ || vtype == REG_EXPAND_SZ {
            Ok(Some(decode_utf16le_z(&bytes)))
        } else {
            Ok(None)
        }
    }

    fn reg_read_multi_string(
        &self,
        subkey: &str,
        value: &str,
    ) -> Result<Option<Vec<String>>, ProviderError> {
        let Some(hkey) = open_hklm_64(subkey)? else {
            return Ok(None);
        };
        let Some((vtype, bytes)) = query_reg_raw(hkey.0, value, subkey)? else {
            return Ok(None);
        };
        if vtype == REG_MULTI_SZ {
            Ok(Some(decode_multi_sz(&bytes)))
        } else if vtype == REG_SZ || vtype == REG_EXPAND_SZ {
            let s = decode_utf16le_z(&bytes);
            Ok(Some(if s.is_empty() { Vec::new() } else { vec![s] }))
        } else {
            Ok(None)
        }
    }

    fn reg_read_dword(&self, subkey: &str, value: &str) -> Result<Option<u32>, ProviderError> {
        let Some(hkey) = open_hklm_64(subkey)? else {
            return Ok(None);
        };
        let Some((vtype, bytes)) = query_reg_raw(hkey.0, value, subkey)? else {
            return Ok(None);
        };
        if vtype == REG_DWORD && bytes.len() == 4 {
            Ok(Some(u32::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3],
            ])))
        } else {
            Ok(None)
        }
    }

    fn reg_enum_subkeys(&self, subkey: &str) -> Result<Option<Vec<String>>, ProviderError> {
        let Some(hkey) = open_hklm_64(subkey)? else {
            return Ok(None);
        };
        let mut names = Vec::new();
        let mut idx = 0u32;
        let mut buf = vec![0u16; 256];
        loop {
            let mut len = buf.len() as u32;
            // SAFETY: hkey.0 is an open registry key handle and buf has len writable UTF-16 code units.
            let err = unsafe {
                RegEnumKeyExW(
                    hkey.0,
                    idx,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if err == ERROR_NO_MORE_ITEMS {
                break;
            }
            if err == ERROR_MORE_DATA {
                buf.resize(buf.len() * 2, 0);
                continue;
            }
            if err != ERROR_SUCCESS {
                return Err(map_win32_err(subkey, err));
            }
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
            idx += 1;
        }
        Ok(Some(names))
    }

    fn reg_enum_values(&self, subkey: &str) -> Result<Option<Vec<(String, String)>>, ProviderError> {
        let Some(hkey) = open_hklm_64(subkey)? else {
            return Ok(None);
        };
        let mut out = Vec::new();
        let mut idx = 0u32;
        let mut name_buf = vec![0u16; 256];
        let mut data_buf = vec![0u8; 512];
        loop {
            let mut name_len = name_buf.len() as u32;
            let mut data_len = data_buf.len() as u32;
            let mut val_type = 0u32;
            // SAFETY: hkey.0 is an open registry key handle and name_buf and data_buf hold name_len UTF-16 units and data_len bytes.
            let err = unsafe {
                RegEnumValueW(
                    hkey.0,
                    idx,
                    Some(PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut val_type),
                    Some(data_buf.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if err == ERROR_NO_MORE_ITEMS {
                break;
            }
            if err == ERROR_MORE_DATA {
                if name_len as usize >= name_buf.len() {
                    name_buf.resize(name_buf.len() * 2, 0);
                }
                if data_len as usize > data_buf.len() {
                    data_buf.resize(data_len as usize + 4, 0);
                }
                continue;
            }
            if err != ERROR_SUCCESS {
                return Err(map_win32_err(subkey, err));
            }
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let vtype = REG_VALUE_TYPE(val_type);
            if vtype == REG_SZ || vtype == REG_EXPAND_SZ {
                let val = decode_utf16le_z(&data_buf[..data_len as usize]);
                out.push((name, val));
            }
            idx += 1;
        }
        Ok(Some(out))
    }

    fn file_exists(&self, path: &Path) -> Result<bool, ProviderError> {
        match fs::metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(ProviderError::AccessDenied(e.to_string()))
            }
            Err(e) => Err(ProviderError::Io(e.to_string())),
        }
    }

    fn is_microsoft_signed(&self, path: &Path) -> Result<SigState, ProviderError> {
        let path_w = path_to_wide_z(path);
        match open_read_handle(&path_w) {
            Ok(_) => {}
            Err(err) if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND => {
                return Ok(SigState::Missing);
            }
            Err(err) => {
                return Err(map_win32_err(&path.display().to_string(), err));
            }
        }

        if let Some(state) = verify_embedded_signature(&path_w) {
            return Ok(state);
        }
        if let Some(state) = verify_catalog_signature(&path_w, true) {
            return Ok(state);
        }
        if let Some(state) = verify_catalog_signature(&path_w, false) {
            return Ok(state);
        }
        Ok(SigState::Unsigned)
    }

    fn original_filename(&self, path: &Path) -> Result<Option<String>, ProviderError> {
        let path_w = path_to_wide_z(path);
        let mut dummy = 0u32;
        // SAFETY: path_w is NUL-terminated UTF-16 alive across the call and dummy is a valid out-pointer.
        let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(path_w.as_ptr()), Some(&mut dummy)) };
        if size == 0 {
            return Ok(None);
        }
        let mut buf = vec![0u8; size as usize];
        // SAFETY: path_w is NUL-terminated UTF-16 and buf has size writable bytes matching GetFileVersionInfoSizeW.
        unsafe {
            GetFileVersionInfoW(
                PCWSTR(path_w.as_ptr()),
                Some(0),
                size,
                buf.as_mut_ptr().cast::<c_void>(),
            )
        }
        .map_err(|e| ProviderError::Io(format!("GetFileVersionInfoW: {e}")))?;

        let mut candidates: Vec<(u16, u16)> = Vec::new();
        let mut trans_ptr: *mut c_void = std::ptr::null_mut();
        let mut trans_len = 0u32;
        // SAFETY: buf holds a valid version-info block populated by GetFileVersionInfoW and trans_ptr/trans_len are valid out-pointers.
        if unsafe {
            VerQueryValueW(
                buf.as_ptr().cast::<c_void>(),
                w!(r"\VarFileInfo\Translation"),
                &mut trans_ptr,
                &mut trans_len,
            )
        }
        .as_bool()
            && !trans_ptr.is_null()
            && trans_len >= 4
        {
            let count = (trans_len as usize) / 4;
            // SAFETY: VerQueryValueW returned a non-null 32-bit-aligned pointer inside buf with at least count * 4 bytes.
            let pairs = unsafe { std::slice::from_raw_parts(trans_ptr.cast::<[u16; 2]>(), count) };
            for pair in pairs {
                candidates.push((pair[0], pair[1]));
            }
        }
        candidates.push((0x0409, 0x04B0));
        candidates.push((0x0409, 0x04E4));
        candidates.push((0x0409, 0x0000));

        for (lang, cp) in candidates {
            let query = format!(r"\StringFileInfo\{lang:04x}{cp:04x}\OriginalFilename");
            let query_w = to_wide_z(&query);
            let mut val_ptr: *mut c_void = std::ptr::null_mut();
            let mut val_len = 0u32;
            // SAFETY: buf holds the version-info block, query_w is NUL-terminated UTF-16, and val_ptr/val_len are valid out-pointers.
            if unsafe {
                VerQueryValueW(
                    buf.as_ptr().cast::<c_void>(),
                    PCWSTR(query_w.as_ptr()),
                    &mut val_ptr,
                    &mut val_len,
                )
            }
            .as_bool()
                && !val_ptr.is_null()
                && val_len > 0
            {
                // SAFETY: VerQueryValueW returned a non-null aligned UTF-16 pointer inside buf of val_len u16 code units.
                let slice =
                    unsafe { std::slice::from_raw_parts(val_ptr.cast::<u16>(), val_len as usize) };
                let trimmed = slice
                    .iter()
                    .copied()
                    .take_while(|&c| c != 0)
                    .collect::<Vec<u16>>();
                let name = String::from_utf16_lossy(&trimmed);
                if !name.is_empty() {
                    return Ok(Some(name));
                }
            }
        }
        Ok(None)
    }

    fn local_accounts(&self) -> Result<Vec<LocalAccount>, ProviderError> {
        let mut buf: *mut u8 = std::ptr::null_mut();
        let mut entries_read = 0u32;
        let mut total_entries = 0u32;
        // SAFETY: server name is null for local machine and buf, entries_read, and total_entries are valid out-pointers.
        let status = unsafe {
            NetUserEnum(
                PCWSTR::null(),
                20,
                FILTER_NORMAL_ACCOUNT,
                &mut buf,
                MAX_PREFERRED_LENGTH,
                &mut entries_read,
                &mut total_entries,
                None,
            )
        };
        let _guard = OwnedNetBuf(buf);
        if status != NERR_Success && status != ERROR_MORE_DATA.0 {
            return Err(map_win32_err("NetUserEnum", WIN32_ERROR(status)));
        }
        if buf.is_null() || entries_read == 0 {
            return Ok(Vec::new());
        }

        let admins = local_admin_usernames();
        // SAFETY: NetUserEnum level 20 succeeded with non-null aligned buf holding entries_read USER_INFO_20 structs, alive under _guard.
        let raw = unsafe {
            std::slice::from_raw_parts(buf.cast::<USER_INFO_20>(), entries_read as usize)
        };
        let mut accounts = Vec::with_capacity(raw.len());
        for entry in raw {
            let name = pwstr_to_string(entry.usri20_name);
            let enabled = (entry.usri20_flags.0 & UF_ACCOUNTDISABLE.0) == 0;
            let password_not_required = (entry.usri20_flags.0 & UF_PASSWD_NOTREQD.0) != 0;
            let is_admin = match &admins {
                Some(set) => set.contains(&name.to_ascii_lowercase()),
                None => is_user_priv_admin(&name),
            };
            accounts.push(LocalAccount {
                name,
                rid: entry.usri20_user_id,
                enabled,
                password_not_required,
                is_admin,
            });
        }
        Ok(accounts)
    }

    fn services(&self) -> Result<Vec<ServiceEntry>, ProviderError> {
        const ROOT: &str = r"SYSTEM\CurrentControlSet\Services";
        let Some(subkeys) = self.reg_enum_subkeys(ROOT)? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for name in subkeys {
            let key = format!(r"{ROOT}\{name}");
            let Ok(Some(image_path)) = self.reg_read_string(&key, "ImagePath") else {
                continue;
            };
            if image_path.trim().is_empty() {
                continue;
            }
            let account = self
                .reg_read_string(&key, "ObjectName")
                .ok()
                .flatten()
                .unwrap_or_default();
            let start_type = self.reg_read_dword(&key, "Start").ok().flatten();
            let service_type = self.reg_read_dword(&key, "Type").ok().flatten();
            out.push(ServiceEntry {
                name,
                image_path,
                account,
                start_type,
                service_type,
            });
        }
        Ok(out)
    }

    fn system_scheduled_tasks(&self) -> Result<Vec<ScheduledTaskEntry>, ProviderError> {
        let _com = ComGuard::init_mta()?;
        // SAFETY: COM is initialized on this thread by _com and TaskScheduler is an in-proc COM class.
        let service: ITaskService =
            unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| map_com_err("TaskScheduler", &e))?;
        let empty = VARIANT::default();
        // SAFETY: service is a valid ITaskService interface and empty VARIANTs select the local machine.
        unsafe { service.Connect(&empty, &empty, &empty, &empty) }
            .map_err(|e| map_com_err("ITaskService::Connect", &e))?;
        // SAFETY: service is connected and the root path BSTR is valid for the call.
        let root = unsafe { service.GetFolder(&BSTR::from(r"\")) }
            .map_err(|e| map_com_err("ITaskService::GetFolder", &e))?;
        let mut out = Vec::new();
        walk_task_folder(&root, 0, &mut out);
        Ok(out)
    }

    fn wmi_command_line_consumers(&self) -> Result<Vec<WmiConsumer>, ProviderError> {
        let _com = ComGuard::init_mta()?;
        let services = connect_wmi(r"ROOT\subscription")?;
        // SAFETY: services is a valid IWbemServices interface with proxy blanket set and the WQL BSTRs are valid.
        let enumerator = unsafe {
            services.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(
                    "SELECT Name, ExecutablePath, CommandLineTemplate FROM CommandLineEventConsumer",
                ),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }
        .map_err(|e| map_com_err("CommandLineEventConsumer query", &e))?;

        let mut out = Vec::new();
        loop {
            let mut objs = [None];
            let mut returned = 0u32;
            // SAFETY: enumerator is a valid IEnumWbemClassObject and objs and returned are valid out-pointers for 1 element.
            let hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned) };
            if hr.is_err() {
                if hr == E_ACCESSDENIED || hr.0 == WBEM_E_ACCESS_DENIED.0 {
                    return Err(ProviderError::AccessDenied(
                        "root\\subscription access denied".to_string(),
                    ));
                }
                return Err(ProviderError::Unavailable(format!(
                    "WMI Next failed (0x{:08x})",
                    hr.0 as u32
                )));
            }
            if returned == 0 {
                break;
            }
            if let Some(obj) = objs[0].take() {
                out.push(WmiConsumer {
                    name: wmi_get_string(&obj, w!("Name")),
                    executable_path: wmi_get_string(&obj, w!("ExecutablePath")),
                    command_line_template: wmi_get_string(&obj, w!("CommandLineTemplate")),
                });
            }
        }
        Ok(out)
    }

    fn defender_status(&self) -> Result<Option<DefenderStatus>, ProviderError> {
        let _com = ComGuard::init_mta()?;
        if security_center_defender_is_active() == Some(false) {
            return Ok(Some(DefenderStatus {
                is_active_av: false,
                real_time_protection_enabled: None,
                tamper_protection_enabled: None,
            }));
        }

        // SAFETY: COM is initialized on this thread by _com and WbemLocator is an in-proc COM class.
        let locator: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| map_com_err("WbemLocator", &e))?;
        // SAFETY: locator is a valid IWbemLocator interface and all BSTR arguments are valid for the call.
        let services = match unsafe {
            locator.ConnectServer(
                &BSTR::from(r"ROOT\Microsoft\Windows\Defender"),
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            )
        } {
            Ok(s) => s,
            Err(e) if e.code().0 == WBEM_E_INVALID_NAMESPACE.0 => return Ok(None),
            Err(e) => return Err(map_com_err(r"ROOT\Microsoft\Windows\Defender", &e)),
        };
        // SAFETY: services is a valid WMI COM proxy and all security parameters are valid constants or null.
        unsafe {
            CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
        }
        .map_err(|e| map_com_err("CoSetProxyBlanket(Defender)", &e))?;

        // SAFETY: services is a valid IWbemServices interface with proxy blanket set and the WQL BSTRs are valid.
        let enumerator = unsafe {
            services.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(
                    "SELECT RealTimeProtectionEnabled, IsTamperProtected, AntivirusEnabled FROM MSFT_MpComputerStatus",
                ),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }
        .map_err(|e| map_com_err("MSFT_MpComputerStatus", &e))?;

        let mut objs = [None];
        let mut returned = 0u32;
        // SAFETY: enumerator is a valid IEnumWbemClassObject and objs and returned are valid out-pointers for 1 element.
        let hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned) };
        if hr.is_err() {
            return Err(ProviderError::Unavailable(format!(
                "MSFT_MpComputerStatus Next failed (0x{:08x})",
                hr.0 as u32
            )));
        }
        if returned == 0 {
            return Ok(None);
        }
        let Some(obj) = objs[0].take() else {
            return Ok(None);
        };
        let rt = wmi_get_bool(&obj, w!("RealTimeProtectionEnabled"));
        let tamper = wmi_get_bool(&obj, w!("IsTamperProtected"));
        Ok(Some(DefenderStatus {
            is_active_av: true,
            real_time_protection_enabled: rt,
            tamper_protection_enabled: tamper,
        }))
    }

    fn firewall_profiles(&self) -> Result<FirewallProfiles, ProviderError> {
        let _com = ComGuard::init_mta()?;
        // SAFETY: COM is initialized on this thread by _com and NetFwPolicy2 is an in-proc COM class.
        let policy: INetFwPolicy2 =
            unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| map_com_err("NetFwPolicy2", &e))?;
        // SAFETY: policy is a valid INetFwPolicy2 COM interface on this thread.
        let domain = unsafe { policy.get_FirewallEnabled(NET_FW_PROFILE2_DOMAIN) }
            .map_err(|e| map_com_err("FirewallEnabled(Domain)", &e))?
            == VARIANT_TRUE;
        // SAFETY: policy is a valid INetFwPolicy2 COM interface on this thread.
        let private = unsafe { policy.get_FirewallEnabled(NET_FW_PROFILE2_PRIVATE) }
            .map_err(|e| map_com_err("FirewallEnabled(Private)", &e))?
            == VARIANT_TRUE;
        // SAFETY: policy is a valid INetFwPolicy2 COM interface on this thread.
        let public = unsafe { policy.get_FirewallEnabled(NET_FW_PROFILE2_PUBLIC) }
            .map_err(|e| map_com_err("FirewallEnabled(Public)", &e))?
            == VARIANT_TRUE;
        Ok(FirewallProfiles {
            domain,
            private,
            public,
        })
    }

    fn firmware_type(&self) -> Result<FirmwareKind, ProviderError> {
        let mut ft = FIRMWARE_TYPE::default();
        // SAFETY: ft is a valid stack out-pointer for GetFirmwareType.
        unsafe { GetFirmwareType(&mut ft) }
            .map_err(|e| ProviderError::Unavailable(format!("GetFirmwareType: {e}")))?;
        Ok(match ft {
            x if x == FirmwareTypeUefi => FirmwareKind::Uefi,
            x if x == FirmwareTypeBios => FirmwareKind::Bios,
            _ => FirmwareKind::Unknown,
        })
    }

    fn os_version(&self) -> Result<OsVersionInfo, ProviderError> {
        const CV: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let build_str = self
            .reg_read_string(CV, "CurrentBuildNumber")?
            .or(self.reg_read_string(CV, "CurrentBuild")?)
            .ok_or_else(|| ProviderError::Unavailable("CurrentBuildNumber missing".to_string()))?;
        let build = build_str
            .trim()
            .parse::<u32>()
            .map_err(|_| ProviderError::Io(format!("invalid build number: {build_str}")))?;
        let ubr = self.reg_read_dword(CV, "UBR").ok().flatten();
        let edition_id = self
            .reg_read_string(CV, "EditionID")
            .ok()
            .flatten()
            .unwrap_or_default();
        let display_version = self
            .reg_read_string(CV, "DisplayVersion")
            .ok()
            .flatten()
            .or_else(|| self.reg_read_string(CV, "ReleaseId").ok().flatten())
            .unwrap_or_default();
        let product_name = self
            .reg_read_string(CV, "ProductName")
            .ok()
            .flatten()
            .unwrap_or_default();
        let installation_type = self
            .reg_read_string(CV, "InstallationType")
            .ok()
            .flatten()
            .unwrap_or_default();
        let is_server = installation_type.to_ascii_lowercase().contains("server")
            || edition_id.to_ascii_lowercase().contains("server")
            || product_name.to_ascii_lowercase().contains("server");

        Ok(OsVersionInfo {
            build,
            ubr,
            edition_id,
            display_version,
            product_name,
            is_server,
        })
    }

    fn last_update_date(&self) -> Result<Option<DateYmd>, ProviderError> {
        let _com = ComGuard::init_mta()?;
        // SAFETY: COM is initialized on this thread by _com and UpdateSession is an in-proc COM class.
        let session: IUpdateSession =
            unsafe { CoCreateInstance(&UpdateSession, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| map_com_err("UpdateSession", &e))?;
        // SAFETY: session is a valid IUpdateSession COM interface on this thread.
        let searcher = unsafe { session.CreateUpdateSearcher() }
            .map_err(|e| map_com_err("CreateUpdateSearcher", &e))?;
        // SAFETY: searcher is a valid IUpdateSearcher COM interface on this thread.
        let total = unsafe { searcher.GetTotalHistoryCount() }
            .map_err(|e| map_com_err("GetTotalHistoryCount", &e))?;
        if total <= 0 {
            return Ok(None);
        }
        let scan = total.min(MAX_WUA_HISTORY_SCAN);
        let mut latest: Option<DateYmd> = None;
        let mut oldest: Option<DateYmd> = None;
        let mut start = 0;
        while start < scan && latest.is_none() {
            let page = (scan - start).min(WUA_HISTORY_PAGE);
            // SAFETY: searcher is valid and start..start + page is within 0..total.
            let history = unsafe { searcher.QueryHistory(start, page) }
                .map_err(|e| map_com_err("QueryHistory", &e))?;
            // SAFETY: history is a valid IUpdateHistoryEntryCollection COM interface.
            let count = unsafe { history.Count() }.map_err(|e| map_com_err("History::Count", &e))?;
            for idx in 0..count {
                // SAFETY: history is valid and idx is within 0..count.
                let Ok(entry) = (unsafe { history.get_Item(idx) }) else {
                    continue;
                };
                // SAFETY: entry is a valid IUpdateHistoryEntry COM interface returning an OLE DATE f64.
                let Some(ymd) = unsafe { entry.Date() }.ok().and_then(ole_date_to_ymd) else {
                    continue;
                };
                if oldest.is_none_or(|cur| ymd < cur) {
                    oldest = Some(ymd);
                }
                // SAFETY: entry is a valid IUpdateHistoryEntry COM interface.
                let op = unsafe { entry.Operation() }.ok();
                // SAFETY: same live objects and thread as the call above.
                let res = unsafe { entry.ResultCode() }.ok();
                if op != Some(uoInstallation) {
                    continue;
                }
                if res != Some(orcSucceeded) && res != Some(orcSucceededWithErrors) {
                    continue;
                }
                // SAFETY: same live objects and thread as the call above.
                let title = unsafe { entry.Title() }.map(|t| t.to_string()).unwrap_or_default();
                if is_windows_update_title(&title) && latest.is_none_or(|cur| ymd > cur) {
                    latest = Some(ymd);
                }
            }
            start += page;
        }
        Ok(latest.or(oldest))
    }

    fn read_hosts_file(&self) -> Result<Option<String>, ProviderError> {
        let path = self.system32_dir()?.join("drivers").join("etc").join("hosts");
        match read_text_lossy(&path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(ProviderError::AccessDenied(e.to_string()))
            }
            Err(e) => Err(ProviderError::Io(e.to_string())),
        }
    }

    fn system32_dir(&self) -> Result<PathBuf, ProviderError> {
        let mut buf = vec![0u16; 260];
        loop {
            // SAFETY: buf is a valid mutable UTF-16 slice passed to GetSystemDirectoryW.
            let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) };
            if len == 0 {
                return Err(ProviderError::Io("GetSystemDirectoryW failed".to_string()));
            }
            if (len as usize) < buf.len() {
                let s = OsString::from_wide(&buf[..len as usize]);
                return Ok(PathBuf::from(s));
            }
            buf.resize(len as usize + 1, 0);
        }
    }

    fn is_user_writable_dir(&self, path: &Path) -> Result<bool, ProviderError> {
        let mut target = path;
        while !target.exists() {
            match target.parent() {
                Some(p) if !p.as_os_str().is_empty() => target = p,
                _ => return Ok(false),
            }
        }

        let target_w = path_to_wide_z(target);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: target_w is NUL-terminated UTF-16 alive across the call and sd is a valid out-pointer freed by _sd_guard.
        let err = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(target_w.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION
                    | GROUP_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION,
                None,
                None,
                None,
                None,
                &mut sd,
            )
        };
        if err != ERROR_SUCCESS {
            return Err(map_win32_err(&target.display().to_string(), err));
        }
        let _sd_guard = OwnedSecurityDescriptor(sd);

        let mut raw_tok = HANDLE::default();
        // SAFETY: GetCurrentProcess returns the valid pseudo-handle and raw_tok is a valid out-pointer closed by _raw_guard.
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
                &mut raw_tok,
            )
        }
        .map_err(|e| ProviderError::Unavailable(format!("OpenProcessToken: {e}")))?;
        let _raw_guard = OwnedHandle(raw_tok);

        let mut admin_sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut admin_len = SECURITY_MAX_SID_SIZE;
        // SAFETY: admin_sid has SECURITY_MAX_SID_SIZE writable bytes and admin_len is a valid in/out pointer.
        unsafe {
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                None,
                Some(PSID(admin_sid.as_mut_ptr().cast())),
                &mut admin_len,
            )
        }
        .map_err(|e| ProviderError::Unavailable(format!("CreateWellKnownSid: {e}")))?;
        let disable = [SID_AND_ATTRIBUTES {
            Sid: PSID(admin_sid.as_mut_ptr().cast()),
            Attributes: 0,
        }];
        let mut std_tok = HANDLE::default();
        // SAFETY: raw_tok is open, disable holds a valid SID pointing into admin_sid, and std_tok is closed by _std_guard.
        unsafe {
            CreateRestrictedToken(
                raw_tok,
                DISABLE_MAX_PRIVILEGE,
                Some(&disable),
                None,
                None,
                &mut std_tok,
            )
        }
        .map_err(|e| ProviderError::Unavailable(format!("CreateRestrictedToken: {e}")))?;
        let _std_guard = OwnedHandle(std_tok);

        let mut imp_tok = HANDLE::default();
        // SAFETY: std_tok is an open token handle and imp_tok is a valid out-pointer closed by _imp_guard.
        unsafe { DuplicateToken(std_tok, SecurityImpersonation, &mut imp_tok) }
            .map_err(|e| ProviderError::Unavailable(format!("DuplicateToken: {e}")))?;
        let _imp_guard = OwnedHandle(imp_tok);

        let mapping = GENERIC_MAPPING {
            GenericRead: FILE_GENERIC_READ.0,
            GenericWrite: FILE_GENERIC_WRITE.0,
            GenericExecute: FILE_GENERIC_EXECUTE.0,
            GenericAll: FILE_ALL_ACCESS.0,
        };
        let mut desired = FILE_ADD_FILE.0 | FILE_WRITE_DATA.0;
        // SAFETY: desired and mapping are valid stack references for MapGenericMask.
        unsafe { MapGenericMask(&mut desired, &mapping) };

        let mut priv_set = PRIVILEGE_SET::default();
        let mut priv_len = std::mem::size_of::<PRIVILEGE_SET>() as u32;
        let mut granted = 0u32;
        let mut access_status = BOOL(0);
        // SAFETY: sd and imp_tok are valid handles alive under their guards, and all out-pointers are valid stack locals.
        unsafe {
            AccessCheck(
                sd,
                imp_tok,
                desired,
                &mapping,
                Some(&mut priv_set),
                &mut priv_len,
                &mut granted,
                &mut access_status,
            )
        }
        .map_err(|e| ProviderError::Unavailable(format!("AccessCheck: {e}")))?;

        Ok(access_status.as_bool())
    }
}

#[cfg(test)]
mod tests {
    use super::{SigState, WindowsProvider, is_system_name, is_windows_update_title, read_text_lossy, signer_state};
    use crate::provider::SystemProvider;

    #[test]
    fn microsoft_name_under_a_non_product_root_is_not_microsoft_signed_ec4() {
        let _why = br_testwhy::why!("Ec4 (f88a64a): OS Integrity marked non-Microsoft signers as Microsoft-signed by name substring; requires MICROSOFT_ROOT chain policy");
        assert_eq!(
            signer_state("Microsoft Windows Fan Tools LLC".to_string(), false),
            SigState::OtherSigned("Microsoft Windows Fan Tools LLC".to_string())
        );
        assert_eq!(
            signer_state("Microsoft Windows".to_string(), true),
            SigState::MicrosoftSigned
        );
        assert_eq!(signer_state(String::new(), false), SigState::Unsigned);
    }

    #[test]
    fn defender_and_store_entries_are_not_windows_updates_b10() {
        let _why = br_testwhy::why!("0.7.1 B10: Defender definitions, installed several times a day, counted as Windows updates, so a PC without updates for 60 days was never reported; they, the Defender platform and Store apps are skipped");
        for no in [
            "Security Intelligence Update for Microsoft Defender Antivirus - KB2267602 (Version 1.467.117.0) - Current Channel (Broad)",
            "Update for Microsoft Defender Antivirus antimalware platform - KB4052623 (Version 4.18.26100.1)",
            "9NRZT3Q9R3DL-Microsoft.WindowsAppRuntime.2",
        ] {
            assert!(!is_windows_update_title(no), "{no}");
        }
        for yes in [
            "Windows 11 Insider Preview 29728.1002 (rs_prerelease)",
            "2026-12 Cumulative Update for Windows 11 Version 25H2 for x64-based Systems (KB5072033) (26200.7462)",
            "Advanced Micro Devices, Inc. Driver Update (32.0.21030.2001)",
            "",
        ] {
            assert!(is_windows_update_title(yes), "{yes}");
        }
    }

    #[test]
    fn a_hosts_file_with_other_bytes_is_still_read_b18() {
        let _why = br_testwhy::why!("0.7.1 B18: one byte that is not UTF-8, for example in a comment, stopped the hosts file check; such bytes are replaced and the entries are still checked");
        let dir = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("br-hosts-{}.txt", std::process::id()));
        std::fs::write(&path, b"# caf\xE9\r\n0.0.0.0 github.com\r\n").unwrap();
        let text = read_text_lossy(&path);
        let _ = std::fs::remove_file(&path);
        assert!(text.unwrap().contains("0.0.0.0 github.com"));
    }

    #[test]
    fn windows_system_binaries_pass_the_microsoft_root_policy_ec4() {
        let _why = br_testwhy::why!("Ec4 (f88a64a): MICROSOFT_ROOT chain policy must still accept real Windows System32 binaries as Microsoft-signed");
        let windir = std::env::var_os("WINDIR").expect("WINDIR");
        for exe in ["sethc.exe", "notepad.exe", "lsass.exe"] {
            let p = std::path::Path::new(&windir).join("System32").join(exe);
            if !p.exists() {
                continue;
            }
            assert_eq!(
                WindowsProvider.is_microsoft_signed(&p).expect("signature"),
                SigState::MicrosoftSigned,
                "{exe}"
            );
        }
    }

    #[test]
    fn the_system_account_is_known_by_its_translated_name_s26_d6() {
        let _why = br_testwhy::why!("sweep 26 D6: Windows in another language names the SYSTEM account of a task in that language, so its tasks counted as tasks of a user; the name Windows gives for the account is compared too");
        let french = ("syst\u{e8}me".to_string(), "autorite nt".to_string());
        for name in ["AUTORITE NT\\Syst\u{e8}me", "Syst\u{e8}me", " autorite nt\\SYST\u{c8}ME ", "SYSTEM", "S-1-5-18"] {
            assert!(is_system_name(name, Some(&french)), "{name}");
        }
        for name in ["PC\\Syst\u{e8}me", "AUTORITE NT\\Invit\u{e9}", "AUTORITE NT", ""] {
            assert!(!is_system_name(name, Some(&french)), "{name}");
        }
        assert!(!is_system_name("AUTORITE NT\\Syst\u{e8}me", None));
    }
}
