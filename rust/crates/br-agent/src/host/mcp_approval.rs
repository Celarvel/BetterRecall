// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP client identity and approval prompts (plan 0.4.2 item 7.3).

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use br_contracts::InstallLayout;
use br_core::ipc::gate_callers::OutsideCaller;
use br_contracts::mcp_prompt::{self, PromptLine, PromptText};
use br_core::ipc::mcp_gate::{
    McpApprovalAnswer, McpApprovalRequest, McpClientCheck, McpClientInfo,
};
use br_osintegrity::{SigState, SystemProvider, WindowsProvider};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{CloseHandle, HINSTANCE, HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOG_NOTIFICATIONS, TASKDIALOGCONFIG, TD_WARNING_ICON,
    TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_USE_HICON_MAIN, TDM_CLICK_BUTTON,
    TDM_ENABLE_BUTTON, TDN_CREATED, TDN_TIMER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, HWND_TOPMOST, LoadIconW, SWP_NOMOVE, SWP_NOSIZE, SendMessageW,
    SetForegroundWindow, SetWindowPos,
};
use windows::core::{HRESULT, PCWSTR};

use crate::native::get_process_image_path_and_creation;
use crate::util::AgentLog;

pub const PROMPT_TIMEOUT_MS: usize = 60_000;

const MAX_HASH_BYTES: u64 = 512 * 1024 * 1024;

fn snapshot() -> HashMap<u32, (u32, String)> {
    let mut map = HashMap::new();
    // SAFETY: CreateToolhelp32Snapshot takes only flags and PID 0; the returned snapshot handle is closed below.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return map;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: snap is an owned toolhelp snapshot and entry has dwSize initialized to size_of::<PROCESSENTRY32W>().
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
            map.insert(entry.th32ProcessID, (entry.th32ParentProcessID, exe));
            // SAFETY: snap is an owned toolhelp snapshot and entry is a valid writable PROCESSENTRY32W.
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    // SAFETY: snap was returned by CreateToolhelp32Snapshot and is closed once here.
    unsafe {
        let _ = CloseHandle(snap);
    }
    map
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcFact {
    pub parent: u32,
    pub exe: String,
    pub image: String,
    pub created: u64,
}

impl ProcFact {
    fn consistent(&self) -> bool {
        Path::new(&self.image)
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&self.exe))
    }
}

// PRIVACY: Verify parent creation time is not newer than child creation time so PID reuse cannot spoof an approved MCP client.
pub fn verified_parent_of(
    child: u32,
    child_created: u64,
    lookup: &dyn Fn(u32) -> Option<ProcFact>,
) -> Option<(u32, ProcFact)> {
    let ppid = lookup(child)?.parent;
    if ppid == 0 || ppid == child {
        return None;
    }
    let f = lookup(ppid)?;
    (f.consistent() && f.created <= child_created).then_some((ppid, f))
}

pub fn walk_to_client(
    server_pid: u32,
    relay: &Path,
    lookup: &dyn Fn(u32) -> Option<ProcFact>,
) -> Option<(u32, ProcFact)> {
    let server = lookup(server_pid)?;
    if !server.consistent() {
        return None;
    }
    let (pid, f) = verified_parent_of(server_pid, server.created, lookup)?;
    if same_file(&f.image, relay) {
        verified_parent_of(pid, f.created, lookup)
    } else {
        Some((pid, f))
    }
}

fn same_file(a: &str, b: &Path) -> bool {
    a.eq_ignore_ascii_case(&b.to_string_lossy())
}

pub(crate) fn file_sha256(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_HASH_BYTES {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

pub fn is_relay_copy(path: &Path, relay: &Path) -> bool {
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    match (size(path), size(relay)) {
        (Some(a), Some(b)) if a == b && a > 0 => {
            file_sha256(path).is_some() && file_sha256(path) == file_sha256(relay)
        }
        _ => false,
    }
}

pub struct McpIdentity {
    relay: PathBuf,
    cache: Mutex<HashMap<(u32, u64), McpClientInfo>>,
}

impl McpIdentity {
    pub fn new(relay: PathBuf) -> Self {
        Self {
            relay,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn resolve(&self, server_pid: i32) -> McpClientInfo {
        let Ok(server_pid) = u32::try_from(server_pid) else {
            return McpClientInfo::unknown();
        };
        let snap = snapshot();
        let lookup = |pid: u32| -> Option<ProcFact> {
            let (parent, exe) = snap.get(&pid)?.clone();
            let (image, created) = get_process_image_path_and_creation(pid)?;
            Some(ProcFact {
                parent,
                exe,
                image,
                created: created?,
            })
        };
        let Some((pid, f)) = walk_to_client(server_pid, &self.relay, &lookup) else {
            return McpClientInfo::unknown();
        };
        let key = (pid, f.created);
        if let Some(hit) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return hit.clone();
        }
        let mut info = describe(Path::new(&f.image), process_command_line(pid).as_deref());
        if info.check != McpClientCheck::RelayCopy && is_relay_copy(Path::new(&f.image), &self.relay)
        {
            info.key = None;
            info.check = McpClientCheck::RelayCopy;
            info.display = format!(
                "A copy of the BetterRecall MCP relay ({})",
                Path::new(&f.image).display()
            );
        }
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() > 64 {
            cache.clear();
        }
        cache.insert(key, info.clone());
        info
    }
}

const INSTALL_CLI_KEY: &str = "install:betterrecall.exe";

// PRIVACY: only this install's own betterrecall.exe with an intact install check gets the fixed key; copies elsewhere and files accepted through developer mode keep the key of their own signature or hash.
fn install_cli_key(
    image: &Path,
    install_dir: &Path,
    verified: impl FnOnce() -> bool,
) -> Option<String> {
    (same_file(&image.to_string_lossy(), &install_dir.join(InstallLayout::CLI_EXE)) && verified())
        .then(|| INSTALL_CLI_KEY.to_string())
}

pub fn describe_caller(
    pid: i32,
    created: Option<u64>,
    connected_image: &str,
    install_dir: &Path,
) -> OutsideCaller {
    let Ok(pid) = u32::try_from(pid) else {
        return OutsideCaller::unknown();
    };
    let Some((image, now_created)) = get_process_image_path_and_creation(pid) else {
        return OutsideCaller::unknown();
    };
    if created.is_none()
        || now_created != created
        || (!connected_image.is_empty() && !image.eq_ignore_ascii_case(connected_image))
    {
        return OutsideCaller::unknown();
    }
    let path = Path::new(&image);
    let cmd = process_command_line(pid);
    let mut info = describe(path, cmd.as_deref());
    if info.check == McpClientCheck::RelayCopy {
        return OutsideCaller { info, once_key: None };
    }
    if let Some(key) = install_cli_key(path, install_dir, || {
        br_core::install_integrity::verify_install_file(install_dir, InstallLayout::CLI_EXE)
            && !br_core::install_integrity::dev_mode_bypassed()
    }) {
        info.key = Some(key);
    }
    // PRIVACY: a pinned script is re-hashed on every call, so a changed script asks again.
    if info.check == McpClientCheck::ScriptHost {
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let script = cmd
            .as_deref()
            .map(split_command_line)
            .and_then(|args| script_of(&file, &args));
        info.key = match script {
            Some(script) if info.key.is_some() => {
                let sp = Path::new(script.trim_matches('"'));
                sp.is_file()
                    .then(|| file_sha256(sp))
                    .flatten()
                    .map(|sha| script_host_key(path, &format!("{script}\n{sha}")))
            }
            _ => None,
        };
    }
    let once_key = info.key.clone().or_else(|| {
        Some(match cmd {
            Some(cmd) => script_host_key(path, &format!("command line:{cmd}")),
            None => format!("process:{pid}:{}", now_created?),
        })
    });
    OutsideCaller { info, once_key }
}

const SCRIPT_HOSTS: &[&str] = &[
    "node.exe", "bun.exe", "deno.exe", "python.exe", "pythonw.exe", "py.exe", "pyw.exe",
    "uv.exe", "uvx.exe", "cmd.exe", "powershell.exe", "pwsh.exe", "wsl.exe", "bash.exe",
    "sh.exe", "wscript.exe", "cscript.exe", "java.exe", "javaw.exe", "ruby.exe", "perl.exe",
    "php.exe", "rundll32.exe", "mshta.exe", "conhost.exe", "dotnet.exe",
];

fn is_script_host(file: &str) -> bool {
    let f = file.to_ascii_lowercase();
    SCRIPT_HOSTS.contains(&f.as_str())
        || (f.starts_with("python") && f.ends_with(".exe"))
        || (f.starts_with("node") && f.ends_with(".exe"))
}

fn describe(path: &Path, command_line: Option<&str>) -> McpClientInfo {
    let mut info = describe_signed(path);
    let file = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // PRIVACY: Scope script-host approvals to one specific script and never grant persistent approval keys to relay copies.
    let file = original_name(path).filter(|n| is_script_host(n)).unwrap_or(file);
    if is_script_host(&file) {
        let script = command_line
            .map(split_command_line)
            .and_then(|args| script_of(&file, &args));
        info.key = match (&info.key, &script) {
            (Some(_), Some(script)) if script_names_one_program(script) => {
                Some(script_host_key(path, script))
            }
            _ => None,
        };
        info.check = McpClientCheck::ScriptHost;
        info.display = match script {
            Some(script) => format!("{} running {}", info.display, shorten(&script, 120)),
            None => format!("{} (a script host)", info.display),
        };
    } else if file.eq_ignore_ascii_case(InstallLayout::MCP_EXE) {
        info.key = None;
        info.check = McpClientCheck::RelayCopy;
        info.display = format!("A copy of the BetterRecall MCP relay ({})", path.display());
    }
    info
}

pub fn script_names_one_program(script: &str) -> bool {
    if script.starts_with("inline:") {
        return true;
    }
    if script.starts_with("module:") {
        return false;
    }
    if let Some(cmd) = script.strip_prefix("cmd:") {
        return !cmd.contains("betterrecall-mcp");
    }
    let s = script.trim_matches('"');
    let b = s.as_bytes();
    (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || s.starts_with("\\\\")
}

pub fn script_host_key(host_image: &Path, script: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(host_image.to_string_lossy().to_lowercase().as_bytes());
    hasher.update(b"\n");
    hasher.update(script.as_bytes());
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("script:{hex}")
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}...")
    }
}

pub fn split_command_line(line: &str) -> Vec<String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::UI::Shell::CommandLineToArgvW;
    let w = wide(line);
    let mut n = 0i32;
    // SAFETY: w is NUL-terminated UTF-16 alive for the call and n is a valid out-pointer; argv is freed via LocalFree below.
    let argv = unsafe { CommandLineToArgvW(PCWSTR(w.as_ptr()), &mut n) };
    if argv.is_null() {
        return Vec::new();
    }
    // SAFETY: argv is a non-null array of n PWSTR entries allocated by CommandLineToArgvW and alive until LocalFree below.
    let args = (0..n.max(0) as usize)
        .map(|i| unsafe { (*argv.add(i)).to_string().unwrap_or_default() })
        .collect();
    // SAFETY: argv was allocated by CommandLineToArgvW via LocalAlloc and is freed once here.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(argv as *mut c_void)));
    }
    args
}

pub fn script_of(host_file: &str, args: &[String]) -> Option<String> {
    let host = host_file.to_ascii_lowercase();
    let rest: &[String] = args.get(1..).unwrap_or(&[]);
    let inline = |code: &str| {
        let hex: String = Sha256::digest(code.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("inline:{hex}")
    };
    let lower = |v: &str| v.trim().to_lowercase();
    let first_positional = |args: &[String], with_value: &[&str], skip_words: &[&str]| {
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            let al = a.to_ascii_lowercase();
            if a.starts_with('-') {
                if with_value.contains(&al.as_str()) {
                    i += 1;
                }
            } else if !skip_words.contains(&al.as_str()) {
                return Some(a.to_string());
            }
            i += 1;
        }
        None
    };
    let found = if host.starts_with("node") || host == "bun.exe" || host == "deno.exe" {
        let script_at = rest
            .iter()
            .position(|a| !a.starts_with('-'))
            .unwrap_or(rest.len());
        let pos = rest[..script_at]
            .iter()
            .position(|a| matches!(a.as_str(), "-e" | "--eval" | "-p" | "--print"));
        match pos {
            Some(i) => return rest.get(i + 1).map(|c| inline(c)),
            None => first_positional(
                rest,
                &[
                    "-r",
                    "--require",
                    "--import",
                    "--loader",
                    "--conditions",
                    "--config",
                ],
                &["run", "x", "exec"],
            ),
        }
    } else if host.starts_with("python") || matches!(host.as_str(), "py.exe" | "pyw.exe") {
        let launcher = matches!(host.as_str(), "py.exe" | "pyw.exe");
        let mut i = 0;
        let mut found = None;
        'args: while i < rest.len() {
            let a = rest[i].as_str();
            if a == "--check-hash-based-pycs" {
                i += 2;
                continue;
            }
            if a.starts_with("--") {
                if matches!(a, "--help" | "--version" | "--help-env" | "--help-xoptions" | "--help-all") {
                    i += 1;
                    continue;
                }
                return None;
            }
            if a == "-" {
                return None;
            }
            if let Some(flags) = a.strip_prefix('-') {
                if launcher && flags.starts_with(|c: char| c.is_ascii_digit()) {
                    i += 1;
                    continue;
                }
                for (j, c) in flags.char_indices() {
                    let tail = &flags[j + c.len_utf8()..];
                    match c {
                        'b' | 'B' | 'd' | 'E' | 'h' | 'i' | 'I' | 'O' | 'P' | 'q' | 's' | 'S'
                        | 'u' | 'v' | 'V' | 'x' | 'R' | '?' => {}
                        'c' => {
                            let code = if tail.is_empty() { rest.get(i + 1)?.as_str() } else { tail };
                            return Some(inline(code));
                        }
                        'm' => {
                            let m = if tail.is_empty() { rest.get(i + 1)?.as_str() } else { tail };
                            return Some(format!("module:{}", lower(m)));
                        }
                        'W' | 'X' => {
                            if tail.is_empty() {
                                i += 1;
                            }
                            i += 1;
                            continue 'args;
                        }
                        _ => return None,
                    }
                }
                i += 1;
                continue;
            }
            found = Some(a.to_string());
            break;
        }
        found
    } else if matches!(host.as_str(), "uv.exe" | "uvx.exe") {
        first_positional(
            rest,
            &[
                "--with",
                "--from",
                "--python",
                "-p",
                "--directory",
                "--project",
                "--with-requirements",
            ],
            &["run", "tool", "x"],
        )
    } else if host == "cmd.exe" {
        let i = rest
            .iter()
            .position(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k"))?;
        let cmd = rest.get(i + 1..)?.join(" ");
        (!cmd.trim().is_empty()).then(|| format!("cmd:{}", lower(&cmd)))
    } else if host == "powershell.exe" || host == "pwsh.exe" {
        let flag = |names: &[&str]| {
            rest.iter()
                .position(|a| names.iter().any(|n| a.eq_ignore_ascii_case(n)))
        };
        if let Some(i) = flag(&["-file", "-f"]) {
            return rest.get(i + 1).map(|f| lower(f));
        }
        if let Some(i) = flag(&["-command", "-c"]) {
            let cmd = rest.get(i + 1..)?.join(" ");
            return (!cmd.trim().is_empty()).then(|| format!("cmd:{}", lower(&cmd)));
        }
        if let Some(i) = flag(&["-encodedcommand", "-enc", "-ec", "-e"]) {
            return rest.get(i + 1).map(|c| inline(c));
        }
        first_positional(
            rest,
            &[
                "-executionpolicy",
                "-ep",
                "-windowstyle",
                "-w",
                "-version",
                "-v",
                "-configurationname",
                "-workingdirectory",
                "-wd",
                "-outputformat",
                "-of",
                "-inputformat",
                "-if",
                "-psconsolefile",
                "-settingsfile",
            ],
            &[],
        )
    } else if host == "wscript.exe" || host == "cscript.exe" {
        rest.iter()
            .find(|a| !a.starts_with("//"))
            .map(|a| a.to_string())
    } else {
        None
    };
    found.map(|f| lower(&f)).filter(|f| !f.is_empty())
}

fn process_command_line(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    type NtQueryInformationProcess =
        unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    // SAFETY: NtQueryInformationProcess matches the ntdll ABI; buf is 8-byte-aligned with len bytes, UNICODE_STRING points into buf on NTSTATUS >= 0, and h is closed before return.
    unsafe {
        let ntdll = GetModuleHandleW(windows::core::w!("ntdll.dll")).ok()?;
        let proc = GetProcAddress(ntdll, windows::core::s!("NtQueryInformationProcess"))?;
        let query = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            NtQueryInformationProcess,
        >(proc);
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut len = 0u32;
        let _ = query(
            h,
            PROCESS_COMMAND_LINE_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut len,
        );
        let mut out = None;
        if len > 0 && len < 1 << 20 {
            let mut buf = vec![0u64; (len as usize).div_ceil(8) + 1];
            let status = query(
                h,
                PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut len,
            );
            if status >= 0 {
                let bytes = *(buf.as_ptr() as *const u16);
                let text = *(buf.as_ptr().cast::<u8>().add(8) as *const *const u16);
                if !text.is_null() {
                    let slice = std::slice::from_raw_parts(text, bytes as usize / 2);
                    out = Some(String::from_utf16_lossy(slice));
                }
            }
        }
        let _ = CloseHandle(h);
        out
    }
}

pub(crate) fn signer_of(path: &Path) -> Option<String> {
    match WindowsProvider.is_microsoft_signed(path) {
        Ok(SigState::MicrosoftSigned) => Some("Microsoft Corporation".to_string()),
        Ok(SigState::OtherSigned(signer)) => Some(signer),
        _ => None,
    }
}

fn original_name(path: &Path) -> Option<String> {
    let name = WindowsProvider.original_filename(path).ok().flatten()?.trim().to_lowercase();
    let name = name.strip_suffix(".mui").unwrap_or(&name).replace('|', "");
    (!name.is_empty()).then_some(name)
}

// PRIVACY: a signed program that was renamed gets a key of its own, so it does not use the approval of the program whose name it took.
fn signed_key(signer: &str, file: &str, original: Option<&str>) -> String {
    let file = file.to_lowercase();
    match original.filter(|o| *o != file) {
        Some(o) => format!("signer:{signer}|{file}|{o}"),
        None => format!("signer:{signer}|{file}"),
    }
}

fn describe_signed(path: &Path) -> McpClientInfo {
    let file = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.clone());
    let shown = path.display().to_string();
    match WindowsProvider.is_microsoft_signed(path) {
        Ok(SigState::MicrosoftSigned) => McpClientInfo {
            key: Some(signed_key("Microsoft Corporation", &file, original_name(path).as_deref())),
            display: format!("{name} ({shown}, signed by Microsoft Corporation)"),
            claim: None,
            check: McpClientCheck::Signed,
        },
        Ok(SigState::OtherSigned(signer)) => McpClientInfo {
            key: Some(signed_key(&signer, &file, original_name(path).as_deref())),
            display: format!("{name} ({shown}, signed by {signer})"),
            claim: None,
            check: McpClientCheck::Signed,
        },
        Ok(SigState::Unsigned) => match file_sha256(path) {
            Some(hash) => McpClientInfo {
                key: Some(format!("sha256:{hash}")),
                display: format!("{name} ({shown}, not signed)"),
                claim: None,
                check: McpClientCheck::Unsigned,
            },
            None => McpClientInfo {
                key: None,
                display: format!("{name} ({shown}, not signed)"),
                claim: None,
                check: McpClientCheck::Unsigned,
            },
        },
        _ => McpClientInfo {
            key: None,
            display: format!("{name} ({shown})"),
            claim: None,
            check: McpClientCheck::Unknown,
        },
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

const ID_ONCE: i32 = 100;
const ID_ALWAYS: i32 = 101;
const ID_15MIN: i32 = 102;
const ID_DENY: i32 = 103;

const ALLOW_DELAY_MS: usize = 500;

fn enable_allow_buttons(dialog: HWND, on: bool) {
    for id in [ID_ONCE, ID_ALWAYS, ID_15MIN] {
        // SAFETY: TDM_ENABLE_BUTTON carries a button id and a flag, no pointers; the dialog ignores ids it does not have.
        unsafe {
            SendMessageW(
                dialog,
                TDM_ENABLE_BUTTON.0 as u32,
                Some(WPARAM(id as usize)),
                Some(LPARAM(on as isize)),
            );
        }
    }
}

unsafe extern "system" fn prompt_callback(
    hwnd: HWND,
    msg: TASKDIALOG_NOTIFICATIONS,
    wparam: WPARAM,
    _lparam: LPARAM,
    data: isize,
) -> HRESULT {
    // SAFETY: Win32 passes a live task dialog HWND and lpCallbackData pointing to abandoned_ref on ask_task_dialog's stack frame, which stays alive until TaskDialogIndirect returns.
    unsafe {
        if msg == TDN_CREATED {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE,
            );
            let _ = SetForegroundWindow(hwnd);
            enable_allow_buttons(hwnd, false);
        } else if msg == TDN_TIMER
            && (wparam.0 >= PROMPT_TIMEOUT_MS || {
                let abandoned = data as *const &dyn Fn() -> bool;
                !abandoned.is_null() && (*abandoned)()
            })
        {
            SendMessageW(
                hwnd,
                TDM_CLICK_BUTTON.0 as u32,
                Some(WPARAM(ID_DENY as usize)),
                Some(LPARAM(0)),
            );
        } else if msg == TDN_TIMER && wparam.0 >= ALLOW_DELAY_MS {
            enable_allow_buttons(hwnd, true);
        }
    }
    S_OK
}

fn check_note(client: &McpClientInfo) -> Option<&'static str> {
    match client.check {
        McpClientCheck::Signed if client.claim.is_some() => {
            Some(mcp_prompt::NOTE_SIGNED_CLAIM)
        }
        McpClientCheck::Signed => None,
        McpClientCheck::Unsigned if client.key.is_some() => {
            Some(mcp_prompt::NOTE_UNSIGNED)
        }
        McpClientCheck::Unsigned => Some(mcp_prompt::NOTE_TOO_LARGE),
        McpClientCheck::ScriptHost if client.key.is_some() => Some(mcp_prompt::NOTE_ONE_SCRIPT),
        McpClientCheck::ScriptHost => Some(mcp_prompt::NOTE_ANY_SCRIPT),
        McpClientCheck::RelayCopy => Some(mcp_prompt::NOTE_RELAY_COPY),
        McpClientCheck::Unknown => Some(mcp_prompt::NOTE_UNKNOWN),
    }
}

pub const PROMPT_FOOTER: &str = mcp_prompt::FOOTER;

pub fn answer_label(answer: McpApprovalAnswer) -> &'static str {
    match answer {
        McpApprovalAnswer::Once => mcp_prompt::ALLOW_ONCE,
        McpApprovalAnswer::Always => mcp_prompt::ALLOW_ALWAYS,
        McpApprovalAnswer::For15Minutes => mcp_prompt::ALLOW_15_MINUTES,
        McpApprovalAnswer::Deny => mcp_prompt::DONT_ALLOW,
    }
}

pub fn answer_id(answer: McpApprovalAnswer) -> &'static str {
    match answer {
        McpApprovalAnswer::Once => "once",
        McpApprovalAnswer::Always => "always",
        McpApprovalAnswer::For15Minutes => "15min",
        McpApprovalAnswer::Deny => "deny",
    }
}

pub fn answer_from_id(line: &str, offered: &[McpApprovalAnswer]) -> Option<McpApprovalAnswer> {
    let id = line.trim();
    offered.iter().copied().find(|a| answer_id(*a) == id)
}

pub fn fluent_request_json(req: &McpApprovalRequest, theme: &str, accent: &str, language: &str) -> String {
    let (main, body) = prompt_text(req);
    let answers: Vec<serde_json::Value> = req
        .answers()
        .into_iter()
        .map(|a| serde_json::json!({ "id": answer_id(a), "label": answer_label(a) }))
        .collect();
    serde_json::json!({
        "main": main,
        "body": body,
        "text": prompt_lines(req),
        "footer": PROMPT_FOOTER,
        "answers": answers,
        "timeoutMs": PROMPT_TIMEOUT_MS,
        "theme": theme,
        "accent": accent,
        "language": language,
    })
    .to_string()
}

pub struct FluentPromptUi<'a> {
    pub install_dir: &'a Path,
    pub theme: &'a str,
    pub accent: &'a str,
    pub language: &'a str,
}

enum FluentOutcome {
    Answered(McpApprovalAnswer),
    Unavailable,
}

fn ask_fluent(
    req: &McpApprovalRequest,
    abandoned: &dyn Fn() -> bool,
    ui: &FluentPromptUi<'_>,
) -> FluentOutcome {
    let exe = InstallLayout::full(ui.install_dir, InstallLayout::UI_EXE);
    if !exe.is_file() {
        return FluentOutcome::Unavailable;
    }
    if !br_core::install_integrity::verify_install_file(ui.install_dir, InstallLayout::UI_EXE) {
        AgentLog::warn("MCP approval: the UI exe does not match the install manifest; using the task dialog");
        return FluentOutcome::Unavailable;
    }
    let mut cmd = Command::new(&exe);
    cmd.arg("--approval-prompt")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .current_dir(br_contracts::DataPaths::ensure_run_dir(
            &br_contracts::DataPaths::home(),
        ));
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            AgentLog::warn_err("MCP approval prompt start", &e.to_string());
            return FluentOutcome::Unavailable;
        }
    };
    // SAFETY: AllowSetForegroundWindow takes only a PID value with no pointer preconditions.
    unsafe {
        let _ = AllowSetForegroundWindow(child.id());
    }
    let request = fluent_request_json(req, ui.theme, ui.accent, ui.language);
    let sent = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(request.as_bytes()).is_ok());
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return FluentOutcome::Unavailable;
    };
    if !sent {
        let _ = child.kill();
        let _ = child.wait();
        return FluentOutcome::Unavailable;
    }
    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::Builder::new()
        .name("BetterRecall.McpPrompt".to_string())
        .spawn(move || {
            let mut line = String::new();
            if BufReader::new(stdout.take(256)).read_line(&mut line).is_ok() && !line.is_empty() {
                let _ = tx.send(line);
            }
        });
    if reader.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return FluentOutcome::Unavailable;
    }
    let offered = req.answers();
    let started = Instant::now();
    let limit = Duration::from_millis(PROMPT_TIMEOUT_MS as u64);
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                let _ = child.wait();
                return FluentOutcome::Answered(
                    answer_from_id(&line, &offered).unwrap_or(McpApprovalAnswer::Deny),
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // PRIVACY: Fail closed to Deny when the caller disconnects or the 60-second prompt timeout expires.
                if abandoned() || started.elapsed() >= limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    return FluentOutcome::Answered(McpApprovalAnswer::Deny);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let status = child.wait();
                AgentLog::warn(&format!(
                    "MCP approval prompt ended without an answer ({status:?}); using the task dialog"
                ));
                return FluentOutcome::Unavailable;
            }
        }
    }
}

pub fn prompt_content(main: &str, body: &str) -> String {
    format!("{main}.\n\n{body}")
}

pub fn prompt_lines(req: &McpApprovalRequest) -> PromptText {
    let mut program = vec![PromptLine::with(mcp_prompt::PROGRAM, &req.client.display)];
    if let Some(claim) = &req.client.claim {
        program.push(PromptLine::with(mcp_prompt::CLAIM, claim));
    }
    program.extend(check_note(&req.client).map(PromptLine::text));
    let mut body = vec![program];
    body.extend(req.detail.as_deref().map(mcp_prompt::detail_lines));
    match req.approval {
        br_contracts::mcp_tools::McpApproval::AskImages => {
            body.push(vec![PromptLine::text(mcp_prompt::NOTE_IMAGES)]);
        }
        br_contracts::mcp_tools::McpApproval::AskEveryCall => {
            body.push(vec![PromptLine::text(mcp_prompt::NOTE_EVERY_CALL)]);
        }
        _ => {}
    }
    PromptText {
        main: PromptLine::with(&format!("{{0}} wants to {}", req.action), &req.client.label()),
        body,
    }
}

pub fn prompt_text(req: &McpApprovalRequest) -> (String, String) {
    let text = prompt_lines(req);
    (text.main.english(), text.body_shown(str::to_string))
}

type TaskDialogIndirectFn = unsafe extern "system" fn(
    *const TASKDIALOGCONFIG,
    *mut i32,
    *mut i32,
    *mut windows::core::BOOL,
) -> HRESULT;

fn task_dialog_indirect() -> Option<TaskDialogIndirectFn> {
    // SAFETY: comctl32.dll stays loaded for the process lifetime and TaskDialogIndirect matches TaskDialogIndirectFn's stdcall ABI.
    unsafe {
        let module = LoadLibraryW(windows::core::w!("comctl32.dll")).ok()?;
        let proc = GetProcAddress(module, windows::core::s!("TaskDialogIndirect"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            TaskDialogIndirectFn,
        >(proc))
    }
}

pub struct McpPrompter {
    // LOCK: Serialize approval dialogs so concurrent MCP calls cannot overlap prompts or steal focus.
    one_at_a_time: Mutex<()>,
}

impl Default for McpPrompter {
    fn default() -> Self {
        Self {
            one_at_a_time: Mutex::new(()),
        }
    }
}

impl McpPrompter {
    pub fn ask(
        &self,
        req: &McpApprovalRequest,
        abandoned: &dyn Fn() -> bool,
        ui: Option<FluentPromptUi<'_>>,
    ) -> McpApprovalAnswer {
        let _one = self.one_at_a_time.lock().unwrap_or_else(|e| e.into_inner());
        if abandoned() {
            return McpApprovalAnswer::Deny;
        }
        if let Some(ui) = ui
            && let FluentOutcome::Answered(a) = ask_fluent(req, abandoned, &ui)
        {
            return a;
        }
        if abandoned() {
            return McpApprovalAnswer::Deny;
        }
        Self::ask_task_dialog(req, abandoned)
    }

    fn ask_task_dialog(req: &McpApprovalRequest, abandoned: &dyn Fn() -> bool) -> McpApprovalAnswer {
        let abandoned_ref: &dyn Fn() -> bool = abandoned;
        let (main, body) = prompt_text(req);
        let labels: Vec<(i32, McpApprovalAnswer, Vec<u16>)> = req
            .answers()
            .into_iter()
            .map(|a| {
                let id = match a {
                    McpApprovalAnswer::Once => ID_ONCE,
                    McpApprovalAnswer::Always => ID_ALWAYS,
                    McpApprovalAnswer::For15Minutes => ID_15MIN,
                    McpApprovalAnswer::Deny => ID_DENY,
                };
                (id, a, wide(answer_label(a)))
            })
            .collect();
        let buttons: Vec<TASKDIALOG_BUTTON> = labels
            .iter()
            .map(|(id, _, text)| TASKDIALOG_BUTTON {
                nButtonID: *id,
                pszButtonText: PCWSTR(text.as_ptr()),
            })
            .collect();
        let title = wide("BetterRecall");
        let body_w = wide(&prompt_content(&main, &body));
        let footer = wide(PROMPT_FOOTER);
        // SAFETY: Passing integer resource ID 1 via without_provenance matches Win32 MAKEINTRESOURCEW(1) for the current module handle.
        let app_icon = unsafe {
            LoadIconW(
                GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0)),
                PCWSTR(std::ptr::without_provenance(1)),
            )
        }
        .ok();
        let mut flags = TDF_CALLBACK_TIMER | TDF_ALLOW_DIALOG_CANCELLATION;
        if app_icon.is_some() {
            flags |= TDF_USE_HICON_MAIN;
        }
        let mut cfg = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            dwFlags: flags,
            pszWindowTitle: PCWSTR(title.as_ptr()),
            pszContent: PCWSTR(body_w.as_ptr()),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: ID_DENY,
            pszFooter: PCWSTR(footer.as_ptr()),
            pfCallback: Some(prompt_callback),
            lpCallbackData: (&abandoned_ref as *const &dyn Fn() -> bool) as isize,
            ..Default::default()
        };
        match app_icon {
            Some(icon) => cfg.Anonymous1.hMainIcon = icon,
            None => cfg.Anonymous1.pszMainIcon = TD_WARNING_ICON,
        }
        let mut pressed = 0i32;
        let hr = match task_dialog_indirect() {
            // SAFETY: cfg, all referenced wide strings, buttons, and abandoned_ref live on this stack frame until synchronous TaskDialogIndirect returns; pressed is a valid out-pointer.
            Some(f) => unsafe {
                f(
                    &cfg,
                    &mut pressed,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            None => HRESULT(-1),
        };
        // PRIVACY: Fail closed to Deny if TaskDialogIndirect fails or returns an unrecognized button ID.
        if hr.is_err() {
            AgentLog::warn(&format!("MCP approval prompt failed: {hr:?}"));
            return McpApprovalAnswer::Deny;
        }
        labels
            .iter()
            .find(|(id, _, _)| *id == pressed)
            .map_or(McpApprovalAnswer::Deny, |(_, a, _)| *a)
    }
}

#[cfg(test)]
mod script_host_tests {
    use super::is_script_host;

    #[test]
    fn script_hosts_are_recognised() {
        let _why = br_testwhy::why!("PRIVACY / M10 (099a624): script hosts like node, python, pwsh, and cmd must be recognised so they cannot receive broad standing MCP approvals");
        for f in ["node.exe", "NODE.EXE", "python3.12.exe", "pwsh.exe", "cmd.exe", "uvx.exe"] {
            assert!(is_script_host(f), "{f}");
        }
        for f in ["claude.exe", "Code.exe", "cursor.exe", "BetterRecall.UI.exe"] {
            assert!(!is_script_host(f), "{f}");
        }
    }
}

#[cfg(test)]
mod install_cli_tests {
    use super::*;

    #[test]
    fn only_the_installed_cli_gets_the_fixed_key() {
        let _why = br_testwhy::why!("PRIVACY / R15: the Recall Gate Allow for betterrecall.exe was tied to its hash or Windows signature, so updates asked again; only this install's own verified file gets the fixed key");
        let dir = Path::new(r"C:\Apps\BetterRecall\app");
        let own = Path::new(r"c:\apps\betterrecall\APP\betterrecall.exe");
        assert_eq!(Some("install:betterrecall.exe".to_string()), install_cli_key(own, dir, || true));
        assert_eq!(None, install_cli_key(own, dir, || false), "failed install check");
        for other in [r"C:\Temp\betterrecall.exe", r"C:\Apps\BetterRecall\app\bin\betterrecall.exe", r"C:\Apps\BetterRecall\app\other.exe"] {
            assert_eq!(None, install_cli_key(Path::new(other), dir, || panic!("not checked")), "{other}");
        }
    }
}

#[cfg(test)]
mod relay_copy_tests {
    use super::is_relay_copy;

    #[test]
    fn renamed_relay_copy_is_a_relay_copy() {
        let _why = br_testwhy::why!("PRIVACY / N14 (cb787a1): a renamed copy of the MCP relay got a standing grant key; relay copies must be detected by size and SHA-256");
        let base = std::env::var_os("BR_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("relay-copy-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let relay = base.join("betterrecall-mcp.exe");
        let copy = base.join("helper.exe");
        let other = base.join("client.exe");
        std::fs::write(&relay, b"relay bytes").unwrap();
        std::fs::write(&copy, b"relay bytes").unwrap();
        std::fs::write(&other, b"other bytes").unwrap();
        assert!(is_relay_copy(&copy, &relay));
        assert!(!is_relay_copy(&other, &relay), "same size, other content");
        assert!(!is_relay_copy(&base.join("missing.exe"), &relay));
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod script_key_tests {
    use super::script_names_one_program;

    #[test]
    fn only_specific_scripts_get_a_key() {
        let _why = br_testwhy::why!("PRIVACY / N13 (45948a8): generic script invocations shared one Always-allow MCP grant; only specific script paths or inline code may get a key");
        assert!(script_names_one_program("c:\\tools\\client\\index.js"));
        assert!(script_names_one_program("inline:ab12"));
        assert!(script_names_one_program("cmd:node c:\\x\\a.js"));
        assert!(!script_names_one_program("index.js"));
        assert!(!script_names_one_program("module:client"));
        assert!(!script_names_one_program(
            "cmd:\"c:\\users\\u\\appdata\\local\\betterrecall\\app\\bin\\betterrecall-mcp.exe\""
        ));
    }
}

#[cfg(test)]
mod signed_key_tests {
    use super::signed_key;

    #[test]
    fn a_renamed_signed_program_has_a_key_of_its_own() {
        let _why = br_testwhy::why!("sweep 24 B2: a lasting approval was bound to the signer and the file name only, so another program of that signer could use it under the same file name; the name from the signed version data counts too");
        let plain = signed_key("X", "Code.exe", Some("code.exe"));
        assert_eq!("signer:X|code.exe", plain, "approvals that exist stay");
        assert_eq!(plain, signed_key("X", "code.exe", None));
        assert_ne!(plain, signed_key("X", "code.exe", Some("other.exe")));
    }
}
