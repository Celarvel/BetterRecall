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
//! Prompt: a topmost task dialog, one at a time, denied after 60 s without an answer.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use br_contracts::InstallLayout;
use br_core::ipc::mcp_gate::{McpApprovalAnswer, McpApprovalRequest, McpClientCheck, McpClientInfo};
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
    HWND_TOPMOST, LoadIconW, SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetForegroundWindow,
    SetWindowPos,
};
use windows::core::{HRESULT, PCWSTR};

use crate::native::get_process_image_path_and_creation;
use crate::util::AgentLog;

/// Seconds before an unanswered prompt counts as Deny.
pub const PROMPT_TIMEOUT_MS: usize = 60_000;

/// Largest unsigned client file hashed for its identity; bigger ones stay unknown.
const MAX_HASH_BYTES: u64 = 512 * 1024 * 1024;

/// One process in the snapshot: parent PID and image file name.
fn parent_map() -> HashMap<u32, u32> {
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
            map.insert(entry.th32ProcessID, entry.th32ParentProcessID);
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

/// `(image path, creation time)` of a live process.
type ProcFacts = (String, u64);

fn facts(pid: u32) -> Option<ProcFacts> {
    let (path, created) = get_process_image_path_and_creation(pid)?;
    Some((path, created?))
}

/// The verified parent of `child`: alive, and started no later than the child.
fn verified_parent(
    parents: &HashMap<u32, u32>,
    child: u32,
    child_created: u64,
) -> Option<(u32, ProcFacts)> {
    let ppid = *parents.get(&child)?;
    if ppid == 0 || ppid == child {
        return None;
    }
    let f = facts(ppid)?;
    (f.1 <= child_created).then_some((ppid, f))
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
        let Some((_, server_created)) = facts(server_pid) else {
            return McpClientInfo::unknown();
        };
        let parents = parent_map();
        let Some((mut pid, mut f)) = verified_parent(&parents, server_pid, server_created) else {
            return McpClientInfo::unknown();
        };
        if same_file(&f.0, &self.relay) {
            match verified_parent(&parents, pid, f.1) {
                Some(next) => (pid, f) = next,
                None => return McpClientInfo::unknown(),
            }
        }
        let key = (pid, f.1);
        if let Some(hit) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return hit.clone();
        }
        let info = describe(Path::new(&f.0));
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() > 64 {
            cache.clear();
        }
        cache.insert(key, info.clone());
        info
    }
}

/// Script hosts and shells: every program run through one of them would share its identity, so
/// they get no identity key and therefore no standing grants ("Always", 15 minutes). Sweep 10 M10.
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

/// Identity and display text for a client image.
fn describe(path: &Path) -> McpClientInfo {
    let mut info = describe_signed(path);
    let file = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if is_script_host(&file) {
        info.key = None;
        info.check = McpClientCheck::ScriptHost;
        info.display = format!("{} (a script host)", info.display);
    } else if file.eq_ignore_ascii_case(InstallLayout::MCP_EXE) {
        // Sweep 12 Fc2: a copy of our relay outside the install is a shared signed identity any
        // program can start; it gets no standing grants.
        info.key = None;
        info.check = McpClientCheck::RelayCopy;
        info.display = format!("A copy of the BetterRecall MCP relay ({})", path.display());
    }
    info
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
        McpClientCheck::ScriptHost => Some(
            "This program runs scripts for other programs, so BetterRecall asks every time.",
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
    pub fn ask(&self, req: &McpApprovalRequest, abandoned: &dyn Fn() -> bool) -> McpApprovalAnswer {
        let _one = self.one_at_a_time.lock().unwrap_or_else(|e| e.into_inner());
        // Sweep 11: a call that waited behind another prompt and is already void shows nothing.
        if abandoned() {
            return McpApprovalAnswer::Deny;
        }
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
                PCWSTR(1 as *const u16),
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
