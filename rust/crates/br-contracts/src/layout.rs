// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::env;
use std::ffi::{OsString, c_void};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, GetFullPathNameW, OPEN_EXISTING,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::{PCWSTR, PWSTR};

use crate::settings::Settings;

pub fn full_path(path: &Path) -> io::Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is empty",
        ));
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains null byte",
        ));
    }
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: wide is NUL-terminated UTF-16 and buf is a valid writable u16 slice.
        let len = unsafe { GetFullPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf), None) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if (len as usize) < buf.len() {
            return Ok(PathBuf::from(OsString::from_wide(&buf[..len as usize])));
        }
        buf.resize(len as usize + 1, 0);
    }
}

pub(crate) fn is_path_fully_qualified(p: &str) -> bool {
    let b = p.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        return true;
    }
    b.len() >= 2 && ((b[0] == b'\\' && b[1] == b'\\') || (b[0] == b'/' && b[1] == b'/'))
}

fn local_app_data() -> PathBuf {
    // SAFETY: SHGetKnownFolderPath returns a CoTaskMem-allocated NUL-terminated UTF-16 string freed before returning.
    unsafe {
        if let Ok(pwstr) = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None) {
            let mut len = 0usize;
            while *pwstr.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(pwstr.0, len);
            let s = OsString::from_wide(slice);
            CoTaskMemFree(Some(pwstr.0.cast()));
            return PathBuf::from(s);
        }
    }
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: OwnedHandle exclusively owns this valid Win32 handle and closes it once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct LocalMem(*mut c_void);
impl Drop for LocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: LocalMem exclusively owns this LocalAlloc buffer and frees it once on drop.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0)));
            }
        }
    }
}

pub struct InstallLayout;

impl InstallLayout {
    pub const AGENT_EXE: &'static str = "BetterRecall.Agent.exe";
    pub const CLI_EXE: &'static str = "betterrecall.exe";
    pub const MCP_EXE: &'static str = "betterrecall-mcp.exe";
    pub const WORKER_EXE: &'static str = r"worker\BetterRecall.Worker.exe";
    pub const UI_EXE: &'static str = r"ui\BetterRecall.UI.exe";

    pub const CLI_SHIM: &'static str = "betterrecall.cmd";

    pub const MCP_RELAY_ENV: &'static str = "BETTERRECALL_MCP_RELAY";
    pub const MCP_STARTED_ENV: &'static str = "BETTERRECALL_MCP_STARTED";
    pub const MCP_RESTART_EXIT_CODE: i32 = 75;

    pub const DEV_BUILD_MARKER: &'static str = ".devbuild";
    pub const INSTALL_MARKER: &'static str = ".install";
    pub const ALLOW_DEFAULT_HOME_FLAG: &'static str = "--allow-default-home";
    pub const FROM_SETUP_FLAG: &'static str = "--from-setup";
    pub const SETUP_RUNNING_EXIT_CODE: i32 = 4;
    pub const UI_SHOW_FLAG: &'static str = "--show";
    pub const UI_ASK_FLAG: &'static str = "--program-ask";
    pub const UI_APPROVAL_FLAG: &'static str = "--approval-prompt";
    pub const UI_SHOT_FLAG: &'static str = "--shot-prompt";
    pub const UI_SIDE_FLAGS: [&'static str; 3] = [Self::UI_ASK_FLAG, Self::UI_APPROVAL_FLAG, Self::UI_SHOT_FLAG];
    pub const UI_SHOW_HOME: [&'static str; 3] = ["--page", "home", Self::UI_SHOW_FLAG];

    pub fn default_install_dir() -> PathBuf {
        local_app_data().join("Programs").join("BetterRecall")
    }

    pub fn full(install_dir: &Path, relative: &str) -> PathBuf {
        let joined = install_dir.join(relative);
        full_path(&joined).unwrap_or(joined)
    }

    pub fn is_version_folder(name: &str) -> bool {
        let Some(dash) = name.rfind('-') else {
            return false;
        };
        if dash == 0 || name.len() - dash - 1 != 12 {
            return false;
        }
        if !name.as_bytes()[0].is_ascii_digit() {
            return false;
        }
        name[dash + 1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    }

    pub fn real_path(path: &Path) -> PathBuf {
        if path.to_string_lossy().trim().is_empty() {
            return path.to_path_buf();
        }
        let Ok(mut full) = full_path(path) else {
            return path.to_path_buf();
        };
        let full_str = full.to_string_lossy();
        if full_str.len() > 3 && full_str.ends_with('\\') {
            full = PathBuf::from(full_str.trim_end_matches('\\'));
        }
        let mut rest: Vec<OsString> = Vec::new();
        let mut cur = Some(full.as_path());
        while let Some(p) = cur {
            if p.exists()
                && let Some(mut real) = final_path(p)
            {
                for part in rest.into_iter().rev() {
                    real.push(part);
                }
                return real;
            }
            if let Some(leaf) = p.file_name()
                && !leaf.is_empty()
            {
                rest.push(leaf.to_os_string());
                cur = p.parent();
            } else {
                break;
            }
        }
        full
    }

    // PRIVACY: dev builds refuse to access the user's real default data home unless explicitly allowed.
    pub fn refuses_home(install_dir: &Path, home: &Path, allow_default_home: bool) -> bool {
        if allow_default_home
            || !DataPaths::is_default_home(home)
            || !install_dir.join(Self::DEV_BUILD_MARKER).exists()
        {
            return false;
        }
        !install_dir.join(Self::INSTALL_MARKER).exists()
    }
}

pub fn final_path(path: &Path) -> Option<PathBuf> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: wide is NUL-terminated UTF-16; returned handle is immediately wrapped in OwnedHandle.
    let h = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .ok()?;
    let _guard = OwnedHandle(h);
    let mut buf = vec![0u16; 1024];
    // SAFETY: h is a live file handle guarded by _guard and buf is a valid writable u16 slice.
    let mut n = unsafe { GetFinalPathNameByHandleW(h, &mut buf, FILE_NAME_NORMALIZED) };
    if n == 0 {
        return None;
    }
    if n as usize >= buf.len() {
        buf.resize(n as usize + 1, 0);
        // SAFETY: h is still alive and buf has been resized to hold the required path length.
        n = unsafe { GetFinalPathNameByHandleW(h, &mut buf, FILE_NAME_NORMALIZED) };
        if n == 0 || n as usize >= buf.len() {
            return None;
        }
    }
    let s = OsString::from_wide(&buf[..n as usize])
        .to_string_lossy()
        .into_owned();
    let cleaned = if s.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(r"\\?\UNC\")) {
        format!(r"\\{}", &s[8..])
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        s
    };
    if cleaned.len() > 3 {
        Some(PathBuf::from(cleaned.trim_end_matches('\\')))
    } else {
        Some(PathBuf::from(cleaned))
    }
}

pub struct DataPaths;

impl DataPaths {
    pub const HOME_ENV: &'static str = "BETTERRECALL_HOME";

    pub fn home() -> PathBuf {
        if let Some(env_val) = env::var_os(Self::HOME_ENV) {
            let s = env_val.to_string_lossy();
            if !s.trim().is_empty() {
                let p = PathBuf::from(env_val);
                return full_path(&p).unwrap_or(p);
            }
        }
        local_app_data().join("BetterRecall")
    }

    pub fn is_default_home(home: &Path) -> bool {
        let normalized = full_path(home).unwrap_or_else(|_| home.to_path_buf());
        let trimmed = normalized
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        let default_home = local_app_data().join("BetterRecall");
        trimmed.eq_ignore_ascii_case(&default_home.to_string_lossy())
    }

    pub fn settings_file(home: &Path) -> PathBuf {
        home.join("settings.json")
    }

    pub fn store_db(home: &Path) -> PathBuf {
        home.join("store.db")
    }

    pub fn keyframes_dir(home: &Path) -> PathBuf {
        home.join("keyframes")
    }

    pub fn replays_dir(home: &Path) -> PathBuf {
        home.join("replays")
    }

    pub fn replay_folders_file(home: &Path) -> PathBuf {
        home.join("replay-folders.json")
    }

    pub fn key_file(home: &Path) -> PathBuf {
        home.join("keys").join("datakey.bin")
    }

    pub fn recovery_key_file(home: &Path) -> PathBuf {
        home.join("keys").join("recovery.bin")
    }

    pub fn key_owner_file(home: &Path) -> PathBuf {
        home.join("keys").join("owner.sid")
    }

    pub fn passphrase_throttle_file(home: &Path) -> PathBuf {
        home.join("keys").join("passphrase-throttle.bin")
    }

    pub fn unlock_password_file(home: &Path) -> PathBuf {
        home.join("keys").join("unlock.bin")
    }

    pub fn ai_key_file(home: &Path) -> PathBuf {
        home.join("keys").join("ai-key.bin")
    }

    pub fn settings_guard_file(home: &Path) -> PathBuf {
        home.join("keys").join("settings-guard.json")
    }

    pub fn bypass_ended_file(home: &Path) -> PathBuf {
        home.join("keys").join("bypass-ended.json")
    }

    pub fn gate_dir(home: &Path) -> PathBuf {
        home.join("gate")
    }

    pub fn gate_rules_file(home: &Path) -> PathBuf {
        Self::gate_dir(home).join("rules.toml")
    }

    pub fn gate_guard_file(home: &Path) -> PathBuf {
        home.join("keys").join("recall-gate-guard.json")
    }

    pub fn gate_rejected_dir(home: &Path) -> PathBuf {
        Self::gate_dir(home).join("rejected")
    }

    pub fn gate_edit_dir(home: &Path) -> PathBuf {
        Self::gate_dir(home).join("edit")
    }

    // PRIVACY: Decides what may be deleted in a folder the user chose, so only names BetterRecall gives its clips match: 20260102T030405678Z.mp4, with or without .enc and .partial.
    pub fn is_replay_file_name(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        let rest = lower.strip_suffix(".partial").unwrap_or(&lower);
        let rest = rest.strip_suffix(".enc").unwrap_or(rest);
        let Some(id) = rest.strip_suffix(".mp4") else {
            return false;
        };
        matches!(id.len(), 16 | 19)
            && id.bytes().enumerate().all(|(i, b)| match i {
                8 => b == b't',
                _ if i == id.len() - 1 => b == b'z',
                _ => b.is_ascii_digit(),
            })
    }

    pub fn models_dir(home: &Path, s: &Settings) -> PathBuf {
        if s.inference.model_dir.trim().is_empty() {
            home.join("models")
        } else {
            PathBuf::from(&s.inference.model_dir)
        }
    }

    pub fn compiled_cache(home: &Path) -> PathBuf {
        home.join("cache").join("compiled")
    }

    pub fn run_dir(home: &Path) -> PathBuf {
        home.join("cache").join("run")
    }

    pub fn ensure_run_dir(home: &Path) -> PathBuf {
        let dir = Self::run_dir(home);
        if std::fs::create_dir_all(&dir).is_ok() {
            dir
        } else {
            env::temp_dir()
        }
    }

    pub fn device_cache(home: &Path) -> PathBuf {
        home.join("cache").join("device.json")
    }

    pub fn amd_faults(home: &Path) -> PathBuf {
        home.join("amd-faults.json")
    }

    pub fn run_figures(home: &Path) -> PathBuf {
        home.join("cache").join("live-hw.json")
    }

    pub fn balance_cache(home: &Path) -> PathBuf {
        home.join("cache").join("balance.json")
    }

    pub fn nsfw_cache(home: &Path) -> PathBuf {
        home.join("cache").join("nsfw.json")
    }

    pub fn ocr_cache(home: &Path) -> PathBuf {
        home.join("cache").join("ocr.json")
    }

    pub fn whisper_cache(home: &Path) -> PathBuf {
        home.join("cache").join("whisper.json")
    }

    pub fn ner_cache(home: &Path) -> PathBuf {
        home.join("cache").join("ner.json")
    }

    pub fn amd_ep_cache(home: &Path) -> PathBuf {
        home.join("cache").join("amd-ep.json")
    }

    pub fn amd_ep_status(home: &Path) -> PathBuf {
        home.join("cache").join("amd-ep-status.json")
    }

    pub fn amd_checked(home: &Path) -> PathBuf {
        home.join("cache").join("amd-checked.json")
    }

    pub fn cpu_threads_cache(home: &Path) -> PathBuf {
        home.join("cache").join("cpu-threads.json")
    }

    pub fn models_needed(home: &Path) -> PathBuf {
        home.join("cache").join("models-needed.json")
    }

    pub fn models_used(home: &Path) -> PathBuf {
        home.join("cache").join("models-used.json")
    }

    pub fn benchmark_files(home: &Path) -> [PathBuf; 8] {
        [
            Self::bench_report(home),
            Self::balance_cache(home),
            Self::ocr_cache(home),
            Self::whisper_cache(home),
            Self::ner_cache(home),
            Self::cpu_threads_cache(home),
            Self::amd_checked(home),
            Self::hwcheck_cache(home),
        ]
    }

    pub fn bench_report(home: &Path) -> PathBuf {
        home.join("cache").join("bench.json")
    }

    pub fn hwcheck_cache(home: &Path) -> PathBuf {
        home.join("cache").join("hwcheck.json")
    }

    pub fn updates_dir(home: &Path) -> PathBuf {
        home.join("cache").join("updates")
    }

    pub fn trust_dir(home: &Path) -> PathBuf {
        Self::updates_dir(home).join("trust")
    }

    pub fn trust_pq_dir(home: &Path) -> PathBuf {
        Self::updates_dir(home).join("trust-pq")
    }

    pub fn trust_eval_dir(home: &Path) -> PathBuf {
        Self::updates_dir(home).join("trust-eval")
    }

    pub fn logs_dir(home: &Path) -> PathBuf {
        home.join("logs")
    }

    pub fn privacy_log_file(home: &Path) -> PathBuf {
        Self::logs_dir(home).join("privacy.log")
    }

    pub fn agent_pid_file(home: &Path) -> PathBuf {
        home.join("agent.pid")
    }

    pub fn export_folders_file(home: &Path) -> PathBuf {
        home.join("export-folders.json")
    }

    pub fn holds_file(home: &Path) -> PathBuf {
        home.join("holds.json")
    }

    pub fn gate_stays_on_notice(home: &Path) -> PathBuf {
        home.join("gate-stays-on-notice")
    }

    pub fn developer_mode_used_file(home: &Path) -> PathBuf {
        home.join("developer-mode-used")
    }

    pub fn mcp_relay(home: &Path) -> PathBuf {
        home.join("app").join("bin").join(InstallLayout::MCP_EXE)
    }
}

pub struct PipeNames;

impl PipeNames {
    pub const AGENT_MUTEX: &'static str = r"Local\BetterRecall.Agent";
    pub const SETUP_MUTEX: &'static str = r"Local\BetterRecall.Setup";
    pub const SETUP_LOCK: &'static str = r"Local\BetterRecall.SetupLock";
    pub const SHOW_LAUNCHER_EVENT: &'static str = r"Local\BetterRecall.UI.ShowLauncher";
    pub const UI_INSTANCE_KEY: &'static str = "BetterRecall.UI";
    pub const AGENT_QUIT_EVENT: &'static str = r"Local\BetterRecall.Agent.Quit";
    pub const UI_QUIT_EVENT: &'static str = r"Local\BetterRecall.UI.Quit";

    pub fn user_sid() -> io::Result<String> {
        // SAFETY: token and SID buffer lifetimes are guarded by OwnedHandle/LocalMem; buf holds TOKEN_USER returned by GetTokenInformation and sid_pwstr is NUL-terminated UTF-16.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
            let _token_guard = OwnedHandle(token);

            let mut needed = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
            if needed == 0 {
                return Err(io::Error::from_raw_os_error(GetLastError().0 as i32));
            }
            let mut buf = vec![0u8; needed as usize];
            GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr().cast::<c_void>()),
                needed,
                &mut needed,
            )
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;

            let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
            let mut sid_pwstr = PWSTR::null();
            ConvertSidToStringSidW(user.User.Sid, &mut sid_pwstr)
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
            let _sid_guard = LocalMem(sid_pwstr.0.cast::<c_void>());
            let mut len = 0usize;
            while *sid_pwstr.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_pwstr.0, len);
            Ok(OsString::from_wide(slice).to_string_lossy().into_owned())
        }
    }

    pub fn base(configured: &str) -> &str {
        for prefix in [r"\\.\pipe\", r"\pipe\"] {
            if configured.len() >= prefix.len()
                && configured.is_char_boundary(prefix.len())
                && configured[..prefix.len()].eq_ignore_ascii_case(prefix)
            {
                return &configured[prefix.len()..];
            }
        }
        configured
    }

    pub fn reserved(configured_base: &str) -> bool {
        let b = Self::base(configured_base);
        ["BetterRecall.ui", "BetterRecall.mcp", "BetterRecall.worker"]
            .iter()
            .any(|r| {
                b.len() >= r.len()
                    && b.is_char_boundary(r.len())
                    && b[..r.len()].eq_ignore_ascii_case(r)
            })
    }

    pub fn public(configured_base: &str, sid: &str, home: &Path) -> String {
        Self::scoped(&format!("{}.{sid}", Self::base(configured_base)), home)
    }

    pub fn mcp(sid: &str, home: &Path) -> String {
        Self::scoped(&format!("BetterRecall.mcp.{sid}"), home)
    }

    pub fn ui(sid: &str, home: &Path) -> String {
        Self::scoped(&format!("BetterRecall.ui.{sid}"), home)
    }

    pub fn crash_trace(worker_pipe: &str) -> String {
        format!(r"Local\{}.trace", Self::base(worker_pipe))
    }

    pub fn prepare_events(worker_pipe: &str) -> (String, String) {
        let base = Self::base(worker_pipe);
        (
            format!(r"Local\{base}.prepare"),
            format!(r"Local\{base}.prepared"),
        )
    }

    pub fn new_worker() -> String {
        let mut bytes = [0u8; 16];
        // SAFETY: bytes is a valid 16-byte writable buffer for the system RNG.
        let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        assert!(status.is_ok(), "BCryptGenRandom failed");
        let mut s = String::with_capacity("BetterRecall.worker.".len() + 32);
        s.push_str("BetterRecall.worker.");
        for b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    pub fn agent_mutex_for(home: &Path) -> String {
        Self::scoped(Self::AGENT_MUTEX, home)
    }

    pub fn setup_mutex_for(home: &Path) -> String {
        Self::scoped(Self::SETUP_MUTEX, home)
    }

    pub fn setup_lock_for(home: &Path) -> String {
        Self::scoped(Self::SETUP_LOCK, home)
    }

    pub fn agent_quit_event_for(home: &Path) -> String {
        Self::scoped(Self::AGENT_QUIT_EVENT, home)
    }

    pub fn show_launcher_event_for(home: &Path) -> String {
        Self::scoped(Self::SHOW_LAUNCHER_EVENT, home)
    }

    pub fn ui_instance_key_for(home: &Path) -> String {
        Self::scoped(Self::UI_INSTANCE_KEY, home)
    }

    pub fn ui_quit_event_for(home: &Path) -> String {
        Self::scoped(Self::UI_QUIT_EVENT, home)
    }

    pub fn scoped(name: &str, home: &Path) -> String {
        if DataPaths::is_default_home(home) {
            return name.to_string();
        }
        name_for_home(name, home)
    }
}

pub const LEGACY_TPM_KEY_NAME: &str = "BetterRecall.DataKeyWrap";

pub fn tpm_key_name_for(home: &Path) -> String {
    name_for_home(LEGACY_TPM_KEY_NAME, home)
}

fn name_for_home(name: &str, home: &Path) -> String {
    let full = full_path(home).unwrap_or_else(|_| home.to_path_buf());
    let trimmed = full
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_uppercase();
    let digest = Sha256::digest(trimmed.as_bytes());
    let mut hex = String::with_capacity(16);
    for &b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02X}");
    }
    format!("{name}.{hex}")
}

pub const RELAY_INSTALL_FILE: &str = "install.path";

pub fn read_install_record(relay_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(relay_dir.join(RELAY_INSTALL_FILE)).ok()?;
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}
