// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP client identity and approval prompts (plan 0.4.2 item 7.3).
//!
//! Identity: the agent walks MCP server -> relay (`<data>\app\bin\betterrecall-mcp.exe`) -> client
//! itself, from the server PID the pipe reported, without trusting what the relay or server say.
//! Each parent must have started before its child; otherwise the PID was reused and the client is
//! unknown. A signed client is keyed by its signer and file name (so an update in a new folder keeps
//! its approvals); an unsigned one by its file SHA-256.
//!
//! Prompt: one at a time, denied after 60 s without an answer. Sweep 12 V27: it is a Fluent window
//! of the UI exe (`--approval-prompt`), started by the agent after checking the exe against the
//! signed manifest, with the request on stdin and the answer on stdout; a topmost task dialog is
//! the fallback when that process cannot start or gives no answer.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use br_contracts::InstallLayout;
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
    TDN_CREATED, TDN_TIMER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, HWND_TOPMOST, LoadIconW, SWP_NOMOVE, SWP_NOSIZE, SendMessageW,
    SetForegroundWindow, SetWindowPos,
};
use windows::core::{HRESULT, PCWSTR};

use crate::native::get_process_image_path_and_creation;
use crate::util::AgentLog;

/// Seconds before an unanswered prompt counts as Deny.
pub const PROMPT_TIMEOUT_MS: usize = 60_000;

/// Largest unsigned client file hashed for its identity; bigger ones stay unknown.
const MAX_HASH_BYTES: u64 = 512 * 1024 * 1024;

/// Each process in a ToolHelp snapshot: parent PID and image file name.
fn snapshot() -> HashMap<u32, (u32, String)> {
    let mut map = HashMap::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return map;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
            map.insert(entry.th32ProcessID, (entry.th32ParentProcessID, exe));
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    map
}

/// What the agent knows about one live process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcFact {
    /// Parent PID from the snapshot (a claim until checked).
    pub parent: u32,
    /// Image file name from the snapshot.
    pub exe: String,
    /// Full image path from an opened process handle.
    pub image: String,
    /// Creation time from the same handle (FILETIME ticks).
    pub created: u64,
}

impl ProcFact {
    /// The snapshot entry and the opened handle describe the same program: a PID reused between
    /// the snapshot and the open shows a different image.
    fn consistent(&self) -> bool {
        Path::new(&self.image)
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&self.exe))
    }
}

/// The verified parent of `child` (sweep 10 M10): the parent handle opens, its image matches the
/// snapshot, and it started no later than the child (a later start means the PID was reused).
/// `None` when any check fails: the client is then unknown (prompts every time, no "Always").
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

/// Walks server -> (relay ->) client with [`verified_parent_of`] at each link.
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

fn file_sha256(path: &Path) -> Option<String> {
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

/// Sweep 13 N14: `path` is a copy of the installed relay under any name: same size and same
/// SHA-256 as `relay` (the size check keeps the hash off most clients).
pub fn is_relay_copy(path: &Path, relay: &Path) -> bool {
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    match (size(path), size(relay)) {
        (Some(a), Some(b)) if a == b && a > 0 => {
            file_sha256(path).is_some() && file_sha256(path) == file_sha256(relay)
        }
        _ => false,
    }
}

/// Resolves and caches MCP client identities by `(client pid, creation time)`.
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

    /// Walks server -> (relay ->) client. Unknown when any link fails the checks.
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
        // Sweep 13 N14: a renamed copy of our relay is still a relay copy (Fc2 looked at the
        // file name only); it gets no standing grants.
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

/// Script hosts and shells: every program run through one of them would share the host's
/// identity, so the key is per script (see [`script_of`]); a host whose script cannot be told
/// gets no key and therefore no standing grants ("Always", 15 minutes). Sweep 10 M10.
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

/// Identity and display text for a client image; `command_line` names the script a script host
/// runs.
fn describe(path: &Path, command_line: Option<&str>) -> McpClientInfo {
    let mut info = describe_signed(path);
    let file = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if is_script_host(&file) {
        // Sweep 10 M10: one identity per script, not per interpreter.
        let script = command_line
            .map(split_command_line)
            .and_then(|args| script_of(&file, &args));
        // Sweep 13 N13: only a script that names one program gets a key (standing grants).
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
        // Sweep 12 Fc2: a copy of our relay outside the install is a shared signed identity any
        // program can start; it gets no standing grants.
        info.key = None;
        info.check = McpClientCheck::RelayCopy;
        info.display = format!("A copy of the BetterRecall MCP relay ({})", path.display());
    }
    info
}

/// Sweep 13 N13: whether a script host's script (as [`script_of`] gives it) names one program:
/// inline code (keyed by its hash) or an absolute script path. A shell command that only starts
/// our relay (`cmd /c "...betterrecall-mcp.exe"`, every shell-started client looks the same), a
/// relative script (`node index.js` in any folder) or a `python -m` module (found through the
/// working folder) could be any program, so it gets no standing grants.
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

/// Identity key of one script under one interpreter: the interpreter's full image path and the
/// script, so two scripts under the same `node.exe` never share a grant (sweep 10 M10).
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

/// Splits a Windows command line the way programs see their arguments.
pub fn split_command_line(line: &str) -> Vec<String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::UI::Shell::CommandLineToArgvW;
    let w = wide(line);
    let mut n = 0i32;
    let argv = unsafe { CommandLineToArgvW(PCWSTR(w.as_ptr()), &mut n) };
    if argv.is_null() {
        return Vec::new();
    }
    let args = (0..n.max(0) as usize)
        .map(|i| unsafe { (*argv.add(i)).to_string().unwrap_or_default() })
        .collect();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(argv as *mut c_void)));
    }
    args
}

/// The script (or module, or inline code) a script host runs, from its arguments (`args[0]` is
/// the host itself). Lowercased; `None` when it cannot be told, so the client stays without
/// standing grants. Pure.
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
    // First argument that is neither an option (nor an option's value) nor a subcommand word
    // (`bun run x`, `deno run x`, `uv tool run x`).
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
        let pos = rest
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
        if let Some(i) = rest.iter().position(|a| a == "-m") {
            return rest.get(i + 1).map(|m| format!("module:{}", lower(m)));
        }
        if let Some(i) = rest.iter().position(|a| a == "-c") {
            return rest.get(i + 1).map(|c| inline(c));
        }
        first_positional(rest, &["-w", "-x", "-q"], &[])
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

/// The command line of a live process (`ProcessCommandLineInformation`), or `None`.
fn process_command_line(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    type NtQueryInformationProcess =
        unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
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
            // u64 storage keeps the UNICODE_STRING's pointer aligned.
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

unsafe extern "system" fn prompt_callback(
    hwnd: HWND,
    msg: TASKDIALOG_NOTIFICATIONS,
    wparam: WPARAM,
    _lparam: LPARAM,
    data: isize,
) -> HRESULT {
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
        } else if msg == TDN_TIMER
            && (wparam.0 >= PROMPT_TIMEOUT_MS || {
                // Sweep 11: `data` points at the caller's `abandoned` check (same thread, alive
                // for the whole TaskDialogIndirect call). Checked on every ~200 ms timer tick.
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
        }
    }
    S_OK
}

/// What the check of the program showed, in the words of the prompt. Only a signature is called
/// checked; nothing is called verified that was not (sweep 12 V3).
fn check_note(client: &McpClientInfo) -> Option<&'static str> {
    match client.check {
        McpClientCheck::Signed if client.claim.is_some() => {
            Some("BetterRecall checked the program's signature, not the name it gives.")
        }
        McpClientCheck::Signed => None,
        McpClientCheck::Unsigned if client.key.is_some() => {
            Some("The program is not signed, so BetterRecall cannot tell who made it.")
        }
        McpClientCheck::Unsigned => Some(
            "The program is not signed and too large to identify, so BetterRecall asks every time.",
        ),
        McpClientCheck::ScriptHost if client.key.is_some() => Some(
            "This program runs scripts for other programs; an approval here covers only this script.",
        ),
        McpClientCheck::ScriptHost => Some(
            "This program runs scripts for other programs and BetterRecall could not tell which one, so it asks every time.",
        ),
        McpClientCheck::RelayCopy => Some(
            "This copy is outside the BetterRecall folder and any program can start it, so BetterRecall asks every time.",
        ),
        McpClientCheck::Unknown => {
            Some("BetterRecall could not check this program, so it asks every time.")
        }
    }
}

/// Footer of the prompt: what happens without an answer.
pub const PROMPT_FOOTER: &str = "No answer in 60 seconds counts as Don't allow.";

/// Button text for an answer, in the in-app dialogs' words ("Allow ...", "Don't ...").
pub fn answer_label(answer: McpApprovalAnswer) -> &'static str {
    match answer {
        McpApprovalAnswer::Once => "Allow once",
        McpApprovalAnswer::Always => "Always allow this program",
        McpApprovalAnswer::For15Minutes => "Allow for 15 minutes",
        McpApprovalAnswer::Deny => "Don't allow",
    }
}

/// V27: answer id on the Fluent prompt's stdin/stdout.
pub fn answer_id(answer: McpApprovalAnswer) -> &'static str {
    match answer {
        McpApprovalAnswer::Once => "once",
        McpApprovalAnswer::Always => "always",
        McpApprovalAnswer::For15Minutes => "15min",
        McpApprovalAnswer::Deny => "deny",
    }
}

/// V27: the answer the Fluent prompt printed, if it is one this request offered. Pure.
pub fn answer_from_id(line: &str, offered: &[McpApprovalAnswer]) -> Option<McpApprovalAnswer> {
    let id = line.trim();
    offered.iter().copied().find(|a| answer_id(*a) == id)
}

/// V27: the request for `BetterRecall.UI.exe --approval-prompt` (one JSON object). Pure.
pub fn fluent_request_json(req: &McpApprovalRequest, theme: &str, accent: &str) -> String {
    let (main, body) = prompt_text(req);
    let answers: Vec<serde_json::Value> = req
        .answers()
        .into_iter()
        .map(|a| serde_json::json!({ "id": answer_id(a), "label": answer_label(a) }))
        .collect();
    serde_json::json!({
        "main": main,
        "body": body,
        "footer": PROMPT_FOOTER,
        "answers": answers,
        "timeoutMs": PROMPT_TIMEOUT_MS,
        "theme": theme,
        "accent": accent,
    })
    .to_string()
}

/// V27: where the Fluent prompt comes from and how it looks.
pub struct FluentPromptUi<'a> {
    pub install_dir: &'a Path,
    pub theme: &'a str,
    pub accent: &'a str,
}

/// V27: the Fluent prompt answered (or was ended: deny), or could not be used (task dialog).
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
    // The prompt process decides what the user allows: start it only while it matches the
    // signed manifest (as for the UI itself, sweep 9 F1).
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
    unsafe {
        let _ = AllowSetForegroundWindow(child.id());
    }
    let request = fluent_request_json(req, ui.theme, ui.accent);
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
                // Anything but an offered answer counts as Don't allow.
                return FluentOutcome::Answered(
                    answer_from_id(&line, &offered).unwrap_or(McpApprovalAnswer::Deny),
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if abandoned() || started.elapsed() >= limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    return FluentOutcome::Answered(McpApprovalAnswer::Deny);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // Ended without an answer (bad request, no window): the task dialog asks instead.
                let status = child.wait();
                AgentLog::warn(&format!(
                    "MCP approval prompt ended without an answer ({status:?}); using the task dialog"
                ));
                return FluentOutcome::Unavailable;
            }
        }
    }
}

/// The prompt's whole content: the request line, then the body.
pub fn prompt_content(main: &str, body: &str) -> String {
    format!("{main}.\n\n{body}")
}

/// Main line and body of the prompt (also used by tests).
pub fn prompt_text(req: &McpApprovalRequest) -> (String, String) {
    let main = format!("{} wants to {}", req.client.label(), req.action);
    let mut body = format!("Program: {}", req.client.display);
    if let Some(claim) = &req.client.claim {
        body.push_str(&format!("\nIt calls itself \"{claim}\"."));
    }
    if let Some(note) = check_note(&req.client) {
        body.push('\n');
        body.push_str(note);
    }
    if let Some(detail) = &req.detail {
        body.push_str("\n\n");
        body.push_str(detail);
    }
    match req.approval {
        br_contracts::mcp_tools::McpApproval::AskImages => body.push_str(
            "\n\nScreenshots can show anything that was on your screen. Private details are blurred, but the AI and any service it uses will see the rest.",
        ),
        br_contracts::mcp_tools::McpApproval::AskEveryCall => {
            body.push_str("\n\nBetterRecall asks every time for this, even with Bypass Permissions on.")
        }
        _ => {}
    }
    (main, body)
}

type TaskDialogIndirectFn = unsafe extern "system" fn(
    *const TASKDIALOGCONFIG,
    *mut i32,
    *mut i32,
    *mut windows::core::BOOL,
) -> HRESULT;

/// `TaskDialogIndirect` exists only in Common Controls 6 (the agent's manifest asks for it); it is
/// looked up at run time so a process without that manifest (tests) still loads.
fn task_dialog_indirect() -> Option<TaskDialogIndirectFn> {
    unsafe {
        let module = LoadLibraryW(windows::core::w!("comctl32.dll")).ok()?;
        let proc = GetProcAddress(module, windows::core::s!("TaskDialogIndirect"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            TaskDialogIndirectFn,
        >(proc))
    }
}

/// Shows one prompt at a time and waits for the answer (Deny after 60 s or on close).
pub struct McpPrompter {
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
    /// Asks the user. With `ui` the Fluent prompt of the UI exe is used (V27); the task dialog is
    /// the fallback, and the only prompt without `ui`.
    pub fn ask(
        &self,
        req: &McpApprovalRequest,
        abandoned: &dyn Fn() -> bool,
        ui: Option<FluentPromptUi<'_>>,
    ) -> McpApprovalAnswer {
        let _one = self.one_at_a_time.lock().unwrap_or_else(|e| e.into_inner());
        // Sweep 11: a call that waited behind another prompt and is already void shows nothing.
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
        // Sweep 12 V27: no main instruction, so no blue heading beside the Fluent dialogs; the
        // request line leads the content instead.
        let body_w = wide(&prompt_content(&main, &body));
        let footer = wide(PROMPT_FOOTER);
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
        // The app icon (resource 1, as on the windows and the tray); the warning icon only when
        // the exe has none.
        match app_icon {
            Some(icon) => cfg.Anonymous1.hMainIcon = icon,
            None => cfg.Anonymous1.pszMainIcon = TD_WARNING_ICON,
        }
        let mut pressed = 0i32;
        let hr = match task_dialog_indirect() {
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
        for f in ["node.exe", "NODE.EXE", "python3.12.exe", "pwsh.exe", "cmd.exe", "uvx.exe"] {
            assert!(is_script_host(f), "{f}");
        }
        for f in ["claude.exe", "Code.exe", "cursor.exe", "BetterRecall.UI.exe"] {
            assert!(!is_script_host(f), "{f}");
        }
    }
}

#[cfg(test)]
mod relay_copy_tests {
    use super::is_relay_copy;

    /// Sweep 13 N14: a renamed copy of the relay is recognised by content, not by name.
    #[test]
    fn renamed_relay_copy_is_a_relay_copy() {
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

    /// Sweep 13 N13: shell-started relays, relative scripts and modules get no standing grants.
    #[test]
    fn only_specific_scripts_get_a_key() {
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
