// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP client identity and approval prompts (plan 0.4.2 item 7.3).

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use br_contracts::InstallLayout;
use br_core::ipc::gate_callers::OutsideCaller;
use br_contracts::mcp_prompt::{self, PromptLine, PromptText};
use br_contracts::mcp_tools::McpApproval;
use br_core::ipc::mcp_gate::{
    KeepCheck, McpApprovalAnswer, McpApprovalReply, McpApprovalRequest, McpClientCheck, McpClientInfo,
};
use br_osintegrity::{SigState, SystemProvider, WindowsProvider};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{CloseHandle, HINSTANCE, HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOG_NOTIFICATIONS, TASKDIALOGCONFIG, TD_WARNING_ICON,
    TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_USE_HICON_MAIN, TDM_CLICK_BUTTON,
    TDM_ENABLE_BUTTON, TDN_CREATED, TDN_TIMER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_TOPMOST, LoadIconW, SWP_NOMOVE, SWP_NOSIZE, SendMessageW,
    SetForegroundWindow, SetWindowPos,
};
use windows::core::{HRESULT, PCWSTR};
use zeroize::Zeroizing;

use super::ui_prompt::{PromptOutcome, run_ui_prompt};
use crate::native::{get_process_image_path_and_creation, process_parents};
use crate::util::AgentLog;

pub const PROMPT_TIMEOUT_MS: usize = 60_000;

const MAX_HASH_BYTES: u64 = 512 * 1024 * 1024;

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
        let snap = process_parents();
        let lookup = |pid: u32| snapshot_lookup(&snap, pid);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliKind {
    Own,
    Copy,
    Other,
}

// PRIVACY: only this install's own betterrecall.exe with an intact install check speaks for the program that started it; a copy or a changed file never does.
fn cli_kind(image: &Path, install_dir: &Path, verified: impl FnOnce() -> bool) -> CliKind {
    let own = install_dir.join(InstallLayout::CLI_EXE);
    let named = image.file_name().zip(own.file_name()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
    if same_file(&image.to_string_lossy(), &own) {
        if verified() { CliKind::Own } else { CliKind::Copy }
    } else if named || is_relay_copy(image, &own) {
        CliKind::Copy
    } else {
        CliKind::Other
    }
}

fn snapshot_lookup(snap: &HashMap<u32, (u32, String)>, pid: u32) -> Option<ProcFact> {
    let (parent, exe) = snap.get(&pid)?.clone();
    let (image, created) = get_process_image_path_and_creation(pid)?;
    Some(ProcFact { parent, exe, image, created: created? })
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
    let Some(created) = created.filter(|c| now_created == Some(*c)) else {
        return OutsideCaller::unknown();
    };
    if !connected_image.is_empty() && !image.eq_ignore_ascii_case(connected_image) {
        return OutsideCaller::unknown();
    }
    let verified = || br_core::install_integrity::verify_install_file(install_dir, InstallLayout::CLI_EXE);
    match cli_kind(Path::new(&image), install_dir, verified) {
        CliKind::Other => describe_program(pid, created, &image),
        CliKind::Copy => {
            let info = McpClientInfo {
                key: None,
                display: format!("A copy of the BetterRecall command line ({image})"),
                claim: None,
                check: McpClientCheck::RelayCopy,
            };
            OutsideCaller {
                info,
                process: Some(process_id(pid, created)),
                ..OutsideCaller::unknown()
            }
        }
        // PRIVACY: the approval belongs to the program that started the command line, never to betterrecall.exe itself, which any program can start.
        CliKind::Own => {
            let snap = process_parents();
            let parent = verified_parent_of(pid, created, &|p| snapshot_lookup(&snap, p));
            match parent {
                Some((parent, f)) => OutsideCaller {
                    via_cli: true,
                    ..describe_program(parent, f.created, &f.image)
                },
                None => OutsideCaller {
                    once_key: Some(process_id(pid, created)),
                    process: Some(process_id(pid, created)),
                    via_cli: true,
                    ..OutsideCaller::unknown()
                },
            }
        }
    }
}

fn process_id(pid: u32, created: u64) -> String {
    format!("process:{pid}:{created}")
}

fn describe_program(pid: u32, created: u64, image: &str) -> OutsideCaller {
    let path = Path::new(image);
    let cmd = process_command_line(pid);
    let info = describe(path, cmd.as_deref());
    let process = Some(process_id(pid, created));
    if info.check == McpClientCheck::RelayCopy {
        return OutsideCaller { info, process, ..OutsideCaller::unknown() };
    }
    let once_key = info.key.clone().or_else(|| match cmd {
        Some(cmd) => Some(script_host_key(path, &format!("command line:{cmd}"))),
        None => process.clone(),
    });
    OutsideCaller { info, once_key, image: image.to_string(), process, via_cli: false }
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
    if is_script_host(&file) {
        let args = command_line.map(split_command_line).unwrap_or_default();
        let pinned = pinned_script(&file, &args);
        let script = script_of(&file, &args);
        let loads_more = pinned.is_none()
            && script.as_deref().is_some_and(|s| s.contains(['\\', '/']) && !s.starts_with("cmd:"));
        info.key = info.key.zip(pinned).and_then(|(host, s)| pinned_script_key(path, &host, &s));
        info.check = McpClientCheck::ScriptHost;
        info.display = match script {
            Some(_) if loads_more => {
                format!("{} running {}", info.display, shorten(&args[1..].join(" "), 120))
            }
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

// PRIVACY: a lasting approval belongs to the signer or content of the script host and to the content of the script, so a change to either asks again.
pub fn pinned_script_key(host_image: &Path, host_key: &str, script: &str) -> Option<String> {
    let path = Path::new(script);
    let sha = path.is_file().then(|| file_sha256(path)).flatten()?;
    Some(script_host_key(host_image, &format!("{host_key}\n{script}\n{sha}")))
}

const NODE_PLAIN: &[&str] = &[
    "--no-warnings", "--trace-warnings", "--no-deprecation", "--trace-deprecation", "--enable-source-maps",
    "--trace-uncaught", "--expose-gc", "--use-system-ca",
];
const PWSH_PLAIN: &[&str] = &["-noprofile", "-nop", "-nologo", "-noninteractive", "-noni", "-sta", "-mta"];
const PWSH_WITH_VALUE: &[&str] =
    &["-executionpolicy", "-ep", "-ex", "-windowstyle", "-w", "-outputformat", "-of"];
const PYTHON_X_PLAIN: &[&str] = &["utf8", "utf8=0", "utf8=1", "dev", "faulthandler", "importtime", "no_debug_ranges"];
const PYTHON_W_PLAIN: &[&str] = &["default", "error", "always", "module", "once", "ignore"];

// PRIVACY: the one script file that a script host runs, and only when every switch before it is known to load no other code and to read none from standard input. An unknown switch, code on the command line, a module and a command prompt get no lasting key; neither do hosts that take code from the folder they are started in (bun, deno, uv).
pub fn pinned_script(host_file: &str, args: &[String]) -> Option<String> {
    let host = host_file.to_ascii_lowercase();
    let rest = args.get(1..)?;
    let script = if host.starts_with("node") {
        pinned_node(rest)
    } else if host.starts_with("python") || matches!(host.as_str(), "py.exe" | "pyw.exe") {
        pinned_python(rest, host.starts_with("py.") || host.starts_with("pyw."))
    } else if host == "powershell.exe" || host == "pwsh.exe" {
        pinned_powershell(rest, host == "pwsh.exe")
    } else if host == "wscript.exe" || host == "cscript.exe" {
        pinned_wscript(rest)
    } else {
        None
    }?;
    let b = script.as_bytes();
    let absolute = (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
        || script.starts_with("\\\\");
    absolute.then(|| script.trim().to_lowercase())
}

fn pinned_node(rest: &[String]) -> Option<&str> {
    let plain = |a: &str| {
        NODE_PLAIN.contains(&a) || a.starts_with("--max-old-space-size=") || a.starts_with("--stack-size=")
    };
    let script = rest.iter().find(|a| !plain(a))?;
    (!script.starts_with('-')).then_some(script)
}

fn pinned_wscript(rest: &[String]) -> Option<&str> {
    let (switches, words): (Vec<&str>, Vec<&str>) =
        rest.iter().map(|a| a.as_str()).partition(|a| a.starts_with("//"));
    let plain = |a: &&str| {
        let a = a.to_ascii_lowercase();
        matches!(a.as_str(), "//b" | "//nologo" | "//i") || a.starts_with("//t:")
    };
    if switches.iter().all(plain) { words.first().copied() } else { None }
}

fn pinned_python(rest: &[String], launcher: bool) -> Option<&str> {
    let mut args = rest.iter().map(|a| a.as_str());
    loop {
        let a = args.next()?;
        let Some(flags) = a.strip_prefix('-') else {
            return Some(a);
        };
        if launcher && flags.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        if flags.is_empty() {
            return None;
        }
        for (j, c) in flags.char_indices() {
            if matches!(c, 'W' | 'X') {
                let tail = &flags[j + 1..];
                let value = if tail.is_empty() { args.next()? } else { tail };
                let plain = if c == 'W' { PYTHON_W_PLAIN } else { PYTHON_X_PLAIN };
                if !plain.contains(&value) {
                    return None;
                }
                break;
            }
            if !"bBdEIOPqsSuvR".contains(c) {
                return None;
            }
        }
    }
}

// PRIVACY: Windows PowerShell takes a bare word as a command, PowerShell 7 as a file.
fn pinned_powershell(rest: &[String], bare_is_file: bool) -> Option<&str> {
    let mut args = rest.iter().map(|a| a.as_str());
    loop {
        let a = args.next()?;
        let l = a.to_ascii_lowercase();
        if matches!(l.as_str(), "-file" | "-f") {
            return args.next();
        }
        if PWSH_WITH_VALUE.contains(&l.as_str()) {
            args.next()?;
        } else if !PWSH_PLAIN.contains(&l.as_str()) {
            return (bare_is_file && !a.starts_with(['-', '/'])).then_some(a);
        }
    }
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
            key: Some(format!(
                "signer:Microsoft Corporation|{}",
                file.to_lowercase()
            )),
            display: format!("{name} ({shown}, signed by Microsoft Corporation)"),
            claim: None,
            check: McpClientCheck::Signed,
        },
        Ok(SigState::OtherSigned(signer)) => McpClientInfo {
            key: Some(format!("signer:{signer}|{}", file.to_lowercase())),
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

// PRIVACY: "always" may be followed by one space and the unlock password, which the core checks before it saves anything.
pub fn reply_from_line(line: &str, offered: &[McpApprovalAnswer]) -> Option<McpApprovalReply> {
    let line = line.trim_end_matches(['\r', '\n']);
    match line.split_once(' ') {
        Some((id, typed)) if id == answer_id(McpApprovalAnswer::Always) && !typed.is_empty() => {
            let answer = answer_from_id(id, offered)?;
            Some(McpApprovalReply { answer, password: Some(Zeroizing::new(typed.to_string())) })
        }
        _ => answer_from_id(line, offered).map(McpApprovalReply::from),
    }
}

fn keep_needs(req: &McpApprovalRequest) -> Option<&'static str> {
    if !req.answers().contains(&McpApprovalAnswer::Always) {
        return None;
    }
    match req.keep {
        KeepCheck::No => None,
        KeepCheck::Hello => Some("hello"),
        KeepCheck::Password => Some("password"),
    }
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
        "keepNeeds": keep_needs(req),
        "passWait": req.pass_wait,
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
    Answered(McpApprovalReply),
    Unavailable,
}

fn ask_fluent(
    req: &McpApprovalRequest,
    abandoned: &dyn Fn() -> bool,
    ui: &FluentPromptUi<'_>,
) -> FluentOutcome {
    let request = Zeroizing::new(fluent_request_json(req, ui.theme, ui.accent, ui.language));
    let limit = Duration::from_millis(PROMPT_TIMEOUT_MS as u64);
    match run_ui_prompt(ui.install_dir, "--approval-prompt", request, limit, abandoned) {
        PromptOutcome::Answer(line) => FluentOutcome::Answered(
            reply_from_line(&line, &req.answers()).unwrap_or(McpApprovalAnswer::Deny.into()),
        ),
        // PRIVACY: Fail closed to Deny when the caller disconnects or the 60-second prompt timeout expires.
        PromptOutcome::Cancelled | PromptOutcome::TimedOut => {
            FluentOutcome::Answered(McpApprovalAnswer::Deny.into())
        }
        PromptOutcome::Ended(status) => {
            AgentLog::warn(&format!(
                "MCP approval prompt ended without an answer ({status:?}); using the task dialog"
            ));
            FluentOutcome::Unavailable
        }
        PromptOutcome::Unavailable => FluentOutcome::Unavailable,
    }
}

pub fn prompt_content(main: &str, body: &str) -> String {
    format!("{main}.\n\n{body}")
}

pub fn prompt_lines(req: &McpApprovalRequest) -> PromptText {
    let mut program = vec![PromptLine::with(mcp_prompt::PROGRAM, &mcp_prompt::plain_name(&req.client.display))];
    if let Some(claim) = &req.client.claim {
        program.push(PromptLine::with(mcp_prompt::CLAIM, &mcp_prompt::plain_name(claim)));
    }
    let reads = req.approval == McpApproval::AskRead;
    let note = if reads && req.client.key.is_none() {
        Some(mcp_prompt::NOTE_READ_UNKNOWN)
    } else {
        check_note(&req.client)
    };
    program.extend(note.map(PromptLine::text));
    if req.via_cli {
        program.push(PromptLine::text(mcp_prompt::NOTE_CLI));
    }
    let mut body = vec![program];
    body.extend(req.detail.as_deref().map(mcp_prompt::detail_lines));
    match req.approval {
        McpApproval::AskRead => {
            body.push(vec![PromptLine::text(mcp_prompt::NOTE_READ)]);
        }
        McpApproval::AskImages => {
            body.push(vec![PromptLine::text(mcp_prompt::NOTE_IMAGES)]);
        }
        McpApproval::AskEveryCall => {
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
    ) -> McpApprovalReply {
        let _one = self.one_at_a_time.lock().unwrap_or_else(|e| e.into_inner());
        if abandoned() {
            return McpApprovalAnswer::Deny.into();
        }
        if let Some(ui) = ui
            && let FluentOutcome::Answered(a) = ask_fluent(req, abandoned, &ui)
        {
            return a;
        }
        if abandoned() {
            return McpApprovalAnswer::Deny.into();
        }
        Self::ask_task_dialog(req, abandoned).into()
    }

    fn ask_task_dialog(req: &McpApprovalRequest, abandoned: &dyn Fn() -> bool) -> McpApprovalAnswer {
        let abandoned_ref: &dyn Fn() -> bool = abandoned;
        let (main, body) = prompt_text(req);
        let labels: Vec<(i32, McpApprovalAnswer, Vec<u16>)> = req
            .answers()
            .into_iter()
            // PRIVACY: this dialog has no password field, so it offers "Always allow" only where Windows Hello confirms it.
            .filter(|a| *a != McpApprovalAnswer::Always || req.keep == KeepCheck::Hello)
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
    fn only_the_installed_cli_speaks_for_its_parent() {
        let _why = br_testwhy::why!("0.8.0 bypass design 3: any program can start betterrecall.exe, so an approval for it opened the history to all of them; only the verified file of this install is looked through to its parent, and copies get no lasting key");
        let dir = Path::new(r"C:\Apps\BetterRecall\app");
        let own = Path::new(r"c:\apps\betterrecall\APP\betterrecall.exe");
        assert_eq!(CliKind::Own, cli_kind(own, dir, || true));
        assert_eq!(CliKind::Copy, cli_kind(own, dir, || false), "failed install check");
        for other in [r"C:\Temp\betterrecall.exe", r"C:\Apps\BetterRecall\app\bin\BetterRecall.exe"] {
            assert_eq!(CliKind::Copy, cli_kind(Path::new(other), dir, || panic!("not checked")), "{other}");
        }
        assert_eq!(CliKind::Other, cli_kind(Path::new(r"C:\Apps\BetterRecall\app\other.exe"), dir, || panic!("not checked")));
    }

    #[test]
    fn a_copy_under_another_name_is_found_by_its_content() {
        let _why = br_testwhy::why!("0.8.0 bypass design 3: a renamed copy of betterrecall.exe would get a lasting key that every program can use; copies are found by size and SHA-256");
        let base = std::env::var_os("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("cli-copy-{}", std::process::id()));
        let own = base.join(InstallLayout::CLI_EXE);
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        let copy = base.join("helper.exe");
        std::fs::write(&own, b"cli bytes").unwrap();
        std::fs::write(&copy, b"cli bytes").unwrap();
        assert_eq!(CliKind::Copy, cli_kind(&copy, &base, || panic!("not checked")));
        std::fs::write(&copy, b"cli bytez").unwrap();
        assert_eq!(CliKind::Other, cli_kind(&copy, &base, || panic!("not checked")));
        let _ = std::fs::remove_dir_all(&base);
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
