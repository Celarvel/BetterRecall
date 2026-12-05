// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Release integrity checks shared by the agent's pipe trust and the GPUI UI start check
//! (R9/R10, `docs\rust-port.md`). Re-exports `br-integrity` so `br-ui` needs no extra dependency.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

pub use br_integrity::{
    CheckOutcome, EnforceAction, INTEGRITY_EXIT_CODE, INTEGRITY_IO_EXIT_CODE, IntegrityError,
    ProgramKind, Purpose, SignedBy, TrustRoot, VerifiedTrust, check_install, embedded_trust_root,
    enforce_decision, enforce_or_exit, exit_code_for, failure_message, failure_message_for,
    is_release_build, log_failure_dev_mode, show_failure_dialog, startup_dev_mode_bypassed,
    startup_key_revoked, startup_signed_by,
};

use crate::log::Log;

/// Last failure logged by [`verify_install_file`], so a client that keeps reconnecting writes
/// one `integrity.log` line per distinct problem, not one per attempt.
static LAST_LOGGED: Mutex<Option<String>> = Mutex::new(None);
static DEV_MODE_BYPASSED: AtomicBool = AtomicBool::new(false);

/// True when an install integrity failure (at startup or on a UI/MCP pipe connection) was logged
/// but not enforced because Developer Mode was on.
pub fn dev_mode_bypassed() -> bool {
    DEV_MODE_BYPASSED.load(Ordering::Acquire) || br_integrity::startup_dev_mode_bypassed()
}

/// Pure decision helper for [`verify_install_file`]: when Developer Mode is on and the error is
/// not a revoked signing key, the failure is not enforced.
pub fn allow_on_failure_in_dev_mode(err: &IntegrityError, dev_mode: bool) -> bool {
    dev_mode && !err.is_revoked_key()
}

/// Sweep 9 F1/O2: true when `rel` (for example `ui\BetterRecall.UI.exe`) inside `install_dir`
/// still has the size and SHA-256 the signed `integrity.json` lists. Always true in a dev or test
/// build (no embedded trust root). A failure goes to the agent log and `integrity.log` once.
///
/// Sweep 9 review 4: a pass is cached per file identity of the file and of `integrity.json` /
/// `integrity.sig.json` (volume serial, file index, size, last write and change time), so a client
/// that connects per call (MCP host) does not re-hash a tens-of-MB exe each time. Any change to
/// one of the three files re-runs the full check.
pub fn verify_install_file(install_dir: &Path, rel: &str) -> bool {
    let v1 = embedded_trust_root();
    let res = match v1 {
        None => Ok(()),
        Some(ref root) => check_install_file_cached(install_dir, rel, &VERIFIED, || {
            let trust = br_integrity::load_startup_trust_with_root(
                root,
                &br_contracts::DataPaths::home(),
                install_dir,
                SystemTime::now(),
            )?;
            check_install_file(install_dir, rel, Some(&trust))
        }),
    };
    match res {
        Ok(()) => true,
        Err(e) => {
            let home = br_contracts::DataPaths::home();
            let dev_mode = br_contracts::developer::read_mode_from_home(&home)
                && br_contracts::developer::machine_flag_present();
            let bypass = allow_on_failure_in_dev_mode(&e, dev_mode);
            let line = e.to_string();
            let mut last = LAST_LOGGED.lock().unwrap_or_else(|p| p.into_inner());
            if bypass {
                DEV_MODE_BYPASSED.store(true, Ordering::Release);
                if last.as_deref() != Some(line.as_str()) {
                    Log::warn(&format!(
                        "install file check failed (dev mode: not enforced): {rel}: {line}"
                    ));
                    br_integrity::log_failure_dev_mode(install_dir, ProgramKind::Headless, &e);
                    *last = Some(line);
                }
                true
            } else {
                if last.as_deref() != Some(line.as_str()) {
                    Log::warn(&format!("install file refused: {rel}: {line}"));
                    br_integrity::log_failure(install_dir, ProgramKind::Headless, &e);
                    *last = Some(line);
                }
                false
            }
        }
    }
}

/// Identity of the three files a passed check depended on (`rel`, `integrity.json`, `.sig.json`).
type Stamps = [FileStamp; 3];
type VerifiedCache = Mutex<HashMap<(PathBuf, String), Stamps>>;

static VERIFIED: std::sync::LazyLock<VerifiedCache> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// What identifies one version of a file without reading it: replacing it (new file index),
/// rewriting it (write/change time) or resizing it changes the stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    volume: u32,
    index: u64,
    size: u64,
    write_time: u64,
    change_time: i64,
    /// Sweep 9 F1r2 (recheck): the change journal's USN of the file. Every data write moves it
    /// and user mode cannot set it, unlike the times; 0 where the volume keeps no journal.
    usn: i64,
}

/// USN of the file behind `h` (`FSCTL_READ_FILE_USN_DATA`), or 0 when there is no journal.
fn file_usn(h: windows::Win32::Foundation::HANDLE) -> i64 {
    use windows::Win32::System::IO::DeviceIoControl;
    const FSCTL_READ_FILE_USN_DATA: u32 = 0x0009_00EB;
    let mut buf = [0u64; 128];
    let mut got = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h,
            FSCTL_READ_FILE_USN_DATA,
            None,
            0,
            Some(buf.as_mut_ptr().cast()),
            std::mem::size_of_val(&buf) as u32,
            Some(&mut got as *mut u32),
            None,
        )
    };
    if ok.is_err() || got < 48 {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), got as usize) };
    let at = |o: usize| i64::from_le_bytes(bytes[o..o + 8].try_into().unwrap_or([0; 8]));
    // USN_RECORD_V2: Usn at 24 (64-bit file ids); V3: at 40 (128-bit ids).
    match u16::from_le_bytes([bytes[4], bytes[5]]) {
        2 => at(24),
        3 | 4 => at(40),
        _ => 0,
    }
}

/// Stamp of the file at `path`, or `None` when it cannot be opened or queried.
pub fn file_stamp(path: &Path) -> Option<FileStamp> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let file = std::fs::File::open(path).ok()?;
    let h = HANDLE(file.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut basic = FILE_BASIC_INFO::default();
    unsafe {
        GetFileInformationByHandle(h, &mut info).ok()?;
        GetFileInformationByHandleEx(
            h,
            FileBasicInfo,
            &mut basic as *mut FILE_BASIC_INFO as *mut std::ffi::c_void,
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
        .ok()?;
    }
    Some(FileStamp {
        volume: info.dwVolumeSerialNumber,
        index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        write_time: (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
            | u64::from(info.ftLastWriteTime.dwLowDateTime),
        change_time: basic.ChangeTime,
        usn: file_usn(h),
    })
}

fn stamps_of(install_dir: &Path, rel: &str) -> Option<Stamps> {
    Some([
        file_stamp(&install_dir.join(rel))?,
        file_stamp(&install_dir.join(br_integrity::INTEGRITY_JSON))?,
        file_stamp(&install_dir.join(br_integrity::INTEGRITY_SIG_JSON))?,
    ])
}

/// Runs `check` unless a pass for the same file identities is cached. A pass is cached only when
/// the stamps taken before and after the check are equal (no change while hashing); a failure
/// drops any cached pass.
pub fn check_install_file_cached(
    install_dir: &Path,
    rel: &str,
    cache: &VerifiedCache,
    check: impl FnOnce() -> Result<(), IntegrityError>,
) -> Result<(), IntegrityError> {
    let key = (install_dir.to_path_buf(), rel.to_ascii_lowercase());
    let before = stamps_of(install_dir, rel);
    if let Some(ref b) = before
        && cache.lock().unwrap_or_else(|p| p.into_inner()).get(&key) == Some(b)
    {
        return Ok(());
    }
    let res = check();
    let mut c = cache.lock().unwrap_or_else(|p| p.into_inner());
    match (&res, before) {
        (Ok(()), Some(b)) if stamps_of(install_dir, rel).as_ref() == Some(&b) => {
            c.insert(key, b);
        }
        _ => {
            c.remove(&key);
        }
    }
    res
}

static DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

/// Shows the integrity error box on its own thread, at most one at a time (a hotkey pressed
/// again while it is open does not stack boxes). For long-running programs (the agent).
pub fn show_failure_dialog_async(msg: String) {
    if DIALOG_OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("BetterRecall.IntegrityDialog".to_string())
        .spawn(move || {
            show_failure_dialog(&msg);
            DIALOG_OPEN.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        DIALOG_OPEN.store(false, Ordering::Release);
    }
}

/// Pure part of [`verify_install_file`]: `Ok` without a trust chain (dev build), else the signed
/// manifest check of that one file under [`Purpose::Startup`].
pub fn check_install_file(
    install_dir: &Path,
    rel: &str,
    trust: Option<&VerifiedTrust>,
) -> Result<(), IntegrityError> {
    match trust {
        None => Ok(()),
        Some(t) => br_integrity::check_single_file(install_dir, t, Purpose::Startup, rel).map(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use br_trust::{
        KeyEntry, KeyStatus, RELEASE_THRESHOLD_V1, ReleasePolicy, Role, RootSet, SigFile,
        TRUST_FORMAT, TrustFile, add_signature, keyid, sign_bytes, verify_chain,
    };
    use p256::ecdsa::SigningKey;
    use p256::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
    use std::collections::BTreeMap;
    use std::fs;

    fn keypair() -> (String, String, String) {
        let sk = SigningKey::random(&mut rand_core::OsRng);
        let private = sk.to_pkcs8_pem(LineEnding::LF).unwrap().to_string();
        let public = sk
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap();
        let id = keyid(&public).unwrap();
        (id, private, public)
    }

    fn test_trust() -> (String, VerifiedTrust) {
        let (r1_id, r1_priv, r1_pub) = keypair();
        let (r2_id, r2_priv, r2_pub) = keypair();
        let (rel_id, rel_priv, rel_pub) = keypair();
        let mut keys = BTreeMap::new();
        for (id, pub_pem) in [(&r1_id, &r1_pub), (&r2_id, &r2_pub)] {
            keys.insert(
                id.clone(),
                KeyEntry {
                    role: Role::Root,
                    public: pub_pem.clone(),
                    status: None,
                    since: None,
                    retired: None,
                    revoked: None,
                    reason: None,
                    owner: None,
                    added: None,
                    channels: None,
                    mldsa65: None,
                },
            );
        }
        keys.insert(
            rel_id,
            KeyEntry {
                role: Role::Release,
                public: rel_pub,
                status: Some(KeyStatus::Active),
                since: Some(1),
                retired: None,
                revoked: None,
                reason: None,
                owner: Some("Test Maintainer (@test)".to_string()),
                added: Some(1),
                channels: None,
                mldsa65: None,
            },
        );
        let tf = TrustFile {
            format: TRUST_FORMAT,
            version: 1,
            expires: "2030-01-01T00:00:00Z".to_string(),
            root: RootSet {
                threshold: 2,
                keys: vec![r1_id, r2_id],
            },
            release: ReleasePolicy {
                threshold: RELEASE_THRESHOLD_V1,
            },
            keys,
        };
        let bytes = tf.to_canonical_bytes().unwrap();
        let mut sig = SigFile::default();
        add_signature(&mut sig, sign_bytes(&bytes, &r1_priv).unwrap());
        add_signature(&mut sig, sign_bytes(&bytes, &r2_priv).unwrap());
        let verified = verify_chain(&bytes, &sig, &[], SystemTime::now()).unwrap();
        (rel_priv, verified)
    }

    #[test]
    fn ui_exe_checked_against_signed_manifest() {
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"K:\scratch\br-rust\test-tmp"));
        let dir = base.join(format!("br-core-ii-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ui")).unwrap();
        let rel = r"ui\BetterRecall.UI.exe";
        fs::write(dir.join(rel), b"real ui").unwrap();
        let (private, trust) = test_trust();
        let manifest = br_integrity::build_manifest(&dir, "0.4.2").unwrap();
        let bytes = manifest.to_bytes().unwrap();
        let sig = br_integrity::sign_manifest(&bytes, &private).unwrap();
        fs::write(dir.join(br_integrity::INTEGRITY_JSON), &bytes).unwrap();
        fs::write(dir.join(br_integrity::INTEGRITY_SIG_JSON), &sig).unwrap();

        assert!(check_install_file(&dir, rel, Some(&trust)).is_ok());
        assert!(
            check_install_file(&dir, rel, None).is_ok(),
            "dev build trusts by path"
        );

        // O2: another program dropped at the UI path after the agent started.
        fs::write(dir.join(rel), b"powershell copy").unwrap();
        assert!(matches!(
            check_install_file(&dir, rel, Some(&trust)),
            Err(IntegrityError::Changed(_))
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Review 4: a passed check is reused while the files are unchanged; replacing the exe (same
    /// size) or rewriting the manifest re-runs it.
    #[test]
    fn verified_pass_cached_until_a_file_changes() {
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"K:\scratch\br-rust\test-tmp"));
        let dir = base.join(format!("br-core-iic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ui")).unwrap();
        let rel = r"ui\BetterRecall.UI.exe";
        fs::write(dir.join(rel), b"real ui").unwrap();
        let (private, trust) = test_trust();
        let manifest = br_integrity::build_manifest(&dir, "0.4.2").unwrap();
        let bytes = manifest.to_bytes().unwrap();
        let sig = br_integrity::sign_manifest(&bytes, &private).unwrap();
        fs::write(dir.join(br_integrity::INTEGRITY_JSON), &bytes).unwrap();
        fs::write(dir.join(br_integrity::INTEGRITY_SIG_JSON), &sig).unwrap();

        let cache: VerifiedCache = Mutex::new(HashMap::new());
        let runs = std::cell::Cell::new(0);
        let run = || {
            check_install_file_cached(&dir, rel, &cache, || {
                runs.set(runs.get() + 1);
                check_install_file(&dir, rel, Some(&trust))
            })
        };
        assert!(run().is_ok());
        assert!(run().is_ok());
        assert_eq!(1, runs.get(), "second connection must use the cached pass");

        // Same-size replacement through a new file (new file index): checked again, refused.
        let tick = || std::thread::sleep(std::time::Duration::from_millis(60));
        tick();
        let tmp = dir.join("ui").join("swap.tmp");
        fs::write(&tmp, b"evil ui").unwrap();
        fs::remove_file(dir.join(rel)).unwrap();
        fs::rename(&tmp, dir.join(rel)).unwrap();
        assert!(matches!(run(), Err(IntegrityError::Changed(_))));
        assert_eq!(2, runs.get());
        assert!(run().is_err(), "a failure is never cached as a pass");
        assert_eq!(3, runs.get());

        // Original bytes back in place (rewritten): checked again, passes, then cached.
        tick();
        fs::write(dir.join(rel), b"real ui").unwrap();
        assert!(run().is_ok());
        assert_eq!(4, runs.get());
        // Manifest rewritten: checked again.
        tick();
        fs::write(dir.join(br_integrity::INTEGRITY_SIG_JSON), &sig).unwrap();
        assert!(run().is_ok());
        assert_eq!(5, runs.get());
        assert!(run().is_ok());
        assert_eq!(5, runs.get());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dev_mode_allows_changed_exe_but_not_revoked_key() {
        let changed = IntegrityError::Changed(r"ui\BetterRecall.UI.exe".to_string());
        assert!(!allow_on_failure_in_dev_mode(
            &changed,
            br_contracts::developer::active_with(false, false)
        ));
        assert!(!allow_on_failure_in_dev_mode(
            &changed,
            br_contracts::developer::active_with(true, false)
        ));
        assert!(!allow_on_failure_in_dev_mode(
            &changed,
            br_contracts::developer::active_with(false, true)
        ));
        assert!(allow_on_failure_in_dev_mode(
            &changed,
            br_contracts::developer::active_with(true, true)
        ));

        let revoked = IntegrityError::BadSignature(br_trust::TrustError::RevokedKey.to_string());
        assert!(!allow_on_failure_in_dev_mode(&revoked, false));
        assert!(!allow_on_failure_in_dev_mode(&revoked, true));
    }
}
