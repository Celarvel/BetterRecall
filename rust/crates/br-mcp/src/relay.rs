// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! MCP relay (`betterrecall-mcp.exe` when started outside an install folder).

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use br_contracts::{DataPaths, InstallLayout};
use br_integrity::{
    CheckOutcome, EnforceAction, INTEGRITY_EXIT_CODE, ProgramKind, Purpose, TrustRoot,
    check_copy_of, check_install, enforce_outcome_in, load_startup_trust_with_root,
};
use serde_json::Value;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::core::PCWSTR;

use crate::host::{STARTED_METHOD, cancelled_key, request_key_of};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const APP_SUBKEY: &str = r"Software\BetterRecall";
const INSTALL_PATH_VALUE: &str = "InstallPath";
const REINIT_ID: &str = "__betterrecall_relay_reinit__";
const REINIT_KEY: &str = "s:__betterrecall_relay_reinit__";

pub trait ChildWaiter: Send {
    fn try_wait(&mut self) -> io::Result<Option<i32>>;
}

pub struct ProcessWaiter(Child);

impl ChildWaiter for ProcessWaiter {
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        match self.0.try_wait()? {
            Some(status) => Ok(Some(status.code().unwrap_or(1))),
            None => Ok(None),
        }
    }
}

pub struct ChildHandles {
    pub stdin: Box<dyn Write + Send>,
    pub stdout: Box<dyn Read + Send>,
    pub waiter: Box<dyn ChildWaiter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    Integrity(String),
    Other(String),
}

#[derive(Debug, Clone, Copy)]
pub struct RelayConfig {
    pub mutex_poll: Duration,
    pub mutex_max_wait: Duration,
    pub mutex_grace: Duration,
    pub child_poll: Duration,
    pub restart_window: Duration,
    pub max_restarts: usize,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            mutex_poll: Duration::from_millis(500),
            mutex_max_wait: Duration::from_secs(600),
            mutex_grace: Duration::from_secs(5),
            child_poll: Duration::from_millis(250),
            restart_window: Duration::from_secs(60),
            max_restarts: 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayOutcome {
    pub exit_code: i32,
    pub restarts: usize,
}

pub struct RelayDeps<R, W, E, M, S> {
    pub client_in: R,
    pub client_out: W,
    pub stderr: E,
    pub install_dir: PathBuf,
    pub mutex_exists: M,
    pub start_child: S,
    pub config: RelayConfig,
}

#[derive(Clone)]
struct Pending {
    key: String,
    raw_id: String,
    line: Vec<u8>,
    is_init: bool,
    started: bool,
}

struct ChildStdinState {
    stdin: Option<Box<dyn Write + Send>>,
}

pub fn resolve_install_dir(
    args: &[String],
    reg_reader: impl FnOnce() -> Option<PathBuf>,
    default_dir: impl FnOnce() -> PathBuf,
) -> Result<(PathBuf, Vec<String>), String> {
    if args.first().map(String::as_str) == Some("--install") {
        let Some(dir) = args.get(1).filter(|s| !s.trim().is_empty()) else {
            return Err("--install requires a directory".to_string());
        };
        return Ok((PathBuf::from(dir), args[2..].to_vec()));
    }
    if let Some(reg_dir) = reg_reader()
        && !reg_dir.as_os_str().is_empty()
    {
        return Ok((reg_dir, args.to_vec()));
    }
    Ok((default_dir(), args.to_vec()))
}

pub fn read_registry_install_path() -> Option<PathBuf> {
    let subkey: Vec<u16> = OsString::from(APP_SUBKEY)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut hkey = HKEY::default();
    // SAFETY: subkey is a NUL-terminated UTF-16 buffer alive across the call and hkey is a valid out-pointer.
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND || err.is_err() {
        return None;
    }
    struct KeyGuard(HKEY);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: self.0 is an open registry key handle owned by KeyGuard and verified valid above.
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }
    let _guard = KeyGuard(hkey);

    let name: Vec<u16> = OsString::from(INSTALL_PATH_VALUE)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut ty = REG_VALUE_TYPE(0);
    let mut byte_len = 0u32;
    // SAFETY: hkey is open, name is NUL-terminated UTF-16, and ty and byte_len are valid out-pointers.
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut byte_len),
        )
    };
    if err.is_err() || ty != REG_SZ || byte_len == 0 {
        return None;
    }
    let u16_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len];
    let mut actual = (buf.len() * 2) as u32;
    // SAFETY: hkey is open, name is NUL-terminated UTF-16, and buf holds at least actual bytes.
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut actual),
        )
    };
    if err.is_err() || ty != REG_SZ {
        return None;
    }
    let words = (actual as usize) / 2;
    let slice = &buf[..words.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let s = OsString::from_wide(&slice[..end])
        .to_string_lossy()
        .trim()
        .to_string();
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

fn verify_install_outcome(
    install_dir: &Path,
    home: &Path,
    outcome: CheckOutcome,
) -> Result<(), StartError> {
    match enforce_outcome_in(home, install_dir, ProgramKind::Headless, outcome) {
        (EnforceAction::Exit(_), Some(err)) => Err(StartError::Integrity(format!(
            "BetterRecall's files were changed or are damaged ({}). Reinstall BetterRecall.",
            err.offending_path()
        ))),
        (EnforceAction::Exit(_), None) => Err(StartError::Integrity(
            "BetterRecall's files were changed or are damaged. Reinstall BetterRecall.".to_string(),
        )),
        _ => Ok(()),
    }
}

fn relay_copy_outcome(
    install_dir: &Path,
    home: &Path,
    v1: Option<&TrustRoot>,
    copy: &Path,
    now: SystemTime,
) -> CheckOutcome {
    let Some(root_trust) = v1 else {
        return CheckOutcome::Skipped;
    };
    let trust = match load_startup_trust_with_root(root_trust, home, install_dir, now) {
        Ok(t) => t,
        Err(e) => return CheckOutcome::Failed(e),
    };
    match check_copy_of(install_dir, &trust, Purpose::Startup, InstallLayout::MCP_EXE, copy) {
        Ok(signed_by) => CheckOutcome::Ok(signed_by),
        Err(e) => CheckOutcome::Failed(e),
    }
}

pub fn verify_relay_copy(
    install_dir: &Path,
    home: &Path,
    v1: Option<&TrustRoot>,
    copy: &Path,
) -> Result<(), StartError> {
    let outcome = relay_copy_outcome(install_dir, home, v1, copy, SystemTime::now());
    verify_install_outcome(install_dir, home, outcome)
}

pub fn start_real_server(install_dir: &Path, args: &[String]) -> Result<ChildHandles, StartError> {
    let agent_exe = install_dir.join(InstallLayout::AGENT_EXE);
    let mcp_exe = install_dir.join(InstallLayout::MCP_EXE);
    if !agent_exe.is_file() || !mcp_exe.is_file() {
        return Err(StartError::Other(format!(
            "BetterRecall installation not found in '{}'",
            install_dir.display()
        )));
    }
    let home = DataPaths::home();
    for path in br_integrity::remove_known_driver_dumps(install_dir) {
        br_integrity::log_driver_dump_removed_in(&home, install_dir, &path);
    }
    // PRIVACY: verify the install directory integrity before launching the MCP server child.
    verify_install_outcome(install_dir, &home, check_install(install_dir))?;
    let mut child = Command::new(&mcp_exe)
        .args(args)
        .env(InstallLayout::MCP_RELAY_ENV, "1")
        .env(InstallLayout::MCP_STARTED_ENV, "1")
        .current_dir(DataPaths::ensure_run_dir(&home))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| StartError::Other(format!("could not start {}: {e}", mcp_exe.display())))?;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| StartError::Other("missing child stdin".to_string()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| StartError::Other("missing child stdout".to_string()))?;

    Ok(ChildHandles {
        stdin: Box::new(stdin),
        stdout: Box::new(stdout),
        waiter: Box::new(ProcessWaiter(child)),
    })
}

pub fn run_relay<R, W, E, M, S>(deps: RelayDeps<R, W, E, M, S>) -> RelayOutcome
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
    E: Write,
    M: Fn() -> bool,
    S: FnMut(&Path) -> Result<ChildHandles, StartError>,
{
    let RelayDeps {
        client_in,
        client_out,
        mut stderr,
        install_dir,
        mutex_exists,
        mut start_child,
        config,
    } = deps;

    let gate = Arc::new(Mutex::new(ChildStdinState { stdin: None }));
    let pending_gate = Arc::new(Mutex::new(Vec::<Pending>::new()));
    let protocol_version = Arc::new(Mutex::new(Option::<String>::None));
    let client_init = Arc::new(Mutex::new(Option::<Value>::None));
    let out_gate = Arc::new(Mutex::new(client_out));
    let client_ended = Arc::new(AtomicBool::new(false));
    let client_listed = Arc::new(AtomicBool::new(false));

    let gate_in = Arc::clone(&gate);
    let pending_in = Arc::clone(&pending_gate);
    let ended_in = Arc::clone(&client_ended);
    let init_in = Arc::clone(&client_init);
    let listed_in = Arc::clone(&client_listed);
    thread::spawn(move || {
        let mut splitter = LineSplitter::new(client_in);
        while let Some(line) = splitter.read_line() {
            let id = message_id(&line, true);
            let method = id.as_ref().and_then(|_| request_method(&line));
            let is_init = method.as_deref() == Some("initialize");
            if method.as_deref() == Some("tools/list") {
                listed_in.store(true, Ordering::Release);
            }
            if is_init && let Some(params) = initialize_params(&line) {
                *init_in.lock().unwrap_or_else(|e| e.into_inner()) = Some(params);
            }
            // LOCK: acquire gate before pending_gate here and on restart so stdin forwarding and replay never deadlock.
            let mut st = gate_in.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((key, raw_id)) = id {
                pending_in
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Pending {
                        key,
                        raw_id,
                        line: line.clone(),
                        is_init,
                        started: false,
                    });
            } else if let Some(key) = cancelled_key(&line) {
                pending_in.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p.key != key || p.is_init);
            }
            if let Some(ref mut stdin) = st.stdin {
                send_line(stdin, &line);
            }
        }
        let mut st = gate_in.lock().unwrap_or_else(|e| e.into_inner());
        ended_in.store(true, Ordering::Release);
        st.stdin = None;
    });

    let has_pending = || {
        !pending_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    };

    let mut restarts_log: VecDeque<Instant> = VecDeque::new();
    let mut restarts = 0usize;
    let mut first = true;
    let mut last_exit_code = 1;

    loop {
        if !wait_for_mutex_clear(
            &mutex_exists,
            &client_ended,
            &has_pending,
            config.mutex_poll,
            config.mutex_max_wait,
        ) {
            if client_ended.load(Ordering::Acquire) && !has_pending() {
                return RelayOutcome {
                    exit_code: 0,
                    restarts,
                };
            }
            let _ = writeln!(
                stderr,
                "betterrecall-mcp: timed out waiting for BetterRecall installer"
            );
            fail_pending(
                &pending_gate,
                &out_gate,
                "BetterRecall is still updating: restart your MCP client to reconnect.",
            );
            return RelayOutcome {
                exit_code: if first { 1 } else { last_exit_code },
                restarts,
            };
        }

        if client_ended.load(Ordering::Acquire) && !has_pending() {
            return RelayOutcome {
                exit_code: 0,
                restarts,
            };
        }

        let child = match start_child(&install_dir) {
            Ok(c) => c,
            Err(_) if mutex_exists() => continue,
            Err(StartError::Integrity(msg)) => {
                let _ = writeln!(stderr, "betterrecall-mcp: {msg}");
                fail_pending(
                    &pending_gate,
                    &out_gate,
                    "BetterRecall's files failed integrity verification: reinstall BetterRecall.",
                );
                return RelayOutcome {
                    exit_code: INTEGRITY_EXIT_CODE,
                    restarts,
                };
            }
            Err(StartError::Other(msg)) => {
                let _ = writeln!(stderr, "betterrecall-mcp: {msg}");
                fail_pending(
                    &pending_gate,
                    &out_gate,
                    "BetterRecall could not restart its MCP server: restart your MCP client.",
                );
                return RelayOutcome {
                    exit_code: 1,
                    restarts,
                };
            }
        };

        let ChildHandles {
            mut stdin,
            stdout,
            mut waiter,
        } = child;

        let mut reinit_pending = false;
        {
            // LOCK: hold gate while replaying protocol_version, client_init, and pending_gate so client input cannot interleave.
            let mut st = gate.lock().unwrap_or_else(|e| e.into_inner());
            if !first
                && let Some(ver) = protocol_version
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            {
                let original = client_init
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let reinit_line = reinit_request(&ver, original.as_ref());
                send_line(&mut *stdin, &reinit_line);
                reinit_pending = true;
            }
            let again: Vec<Pending> = pending_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            for p in &again {
                send_line(&mut *stdin, &p.line);
            }
            if client_ended.load(Ordering::Acquire) {
                drop(stdin);
                st.stdin = None;
            } else {
                st.stdin = Some(stdin);
            }
        }
        if restart_needs_list_changed(first, reinit_pending, client_listed.load(Ordering::Acquire)) {
            write_client(&out_gate, LIST_CHANGED_LINE);
        }

        let pending_pump = Arc::clone(&pending_gate);
        let proto_pump = Arc::clone(&protocol_version);
        let out_pump = Arc::clone(&out_gate);
        let pump_handle = thread::spawn(move || {
            let mut splitter = LineSplitter::new(stdout);
            while let Some(line) = splitter.read_line() {
                if let Some(key) = request_key_of(&line, STARTED_METHOD) {
                    let mut guard = pending_pump.lock().unwrap_or_else(|e| e.into_inner());
                    guard.iter_mut().filter(|p| p.key == key).for_each(|p| p.started = true);
                    continue;
                }
                if let Some((key, _)) = message_id(&line, false) {
                    if reinit_pending && key == REINIT_KEY {
                        reinit_pending = false;
                        write_client(&out_pump, LIST_CHANGED_LINE);
                        continue;
                    }
                    let mut answered_init = false;
                    {
                        let mut guard = pending_pump.lock().unwrap_or_else(|e| e.into_inner());
                        guard.retain(|p| {
                            if p.key == key {
                                if p.is_init {
                                    answered_init = true;
                                }
                                false
                            } else {
                                true
                            }
                        });
                    }
                    if answered_init
                        && let Some(ver) = extract_protocol_version(&line)
                    {
                        *proto_pump.lock().unwrap_or_else(|e| e.into_inner()) = Some(ver);
                    }
                }
                write_client(&out_pump, &line);
            }
        });

        let mut last_mutex_seen: Option<Instant> = None;
        let code = loop {
            if mutex_exists() {
                last_mutex_seen = Some(Instant::now());
            }
            match waiter.try_wait() {
                Ok(Some(c)) => break c,
                Ok(None) => thread::sleep(config.child_poll),
                Err(_) => break 1,
            }
        };

        let _ = pump_handle.join();
        {
            let mut st = gate.lock().unwrap_or_else(|e| e.into_inner());
            st.stdin = None;
        }

        if client_ended.load(Ordering::Acquire) && !has_pending() {
            return RelayOutcome {
                exit_code: 0,
                restarts,
            };
        }

        if mutex_exists() {
            last_mutex_seen = Some(Instant::now());
        }
        let mutex_recent = last_mutex_seen.is_some_and(|t| t.elapsed() <= config.mutex_grace);
        let should_restart = code == InstallLayout::MCP_RESTART_EXIT_CODE || mutex_recent;

        if !should_restart {
            fail_pending(
                &pending_gate,
                &out_gate,
                "BetterRecall's MCP server stopped: restart your MCP client.",
            );
            return RelayOutcome {
                exit_code: code,
                restarts,
            };
        }

        let now = Instant::now();
        while let Some(&front) = restarts_log.front() {
            if now.duration_since(front) > config.restart_window {
                restarts_log.pop_front();
            } else {
                break;
            }
        }
        if restarts_log.len() >= config.max_restarts {
            fail_pending(
                &pending_gate,
                &out_gate,
                "BetterRecall was updated while this MCP session ran: restart your MCP client to reconnect.",
            );
            return RelayOutcome {
                exit_code: code,
                restarts,
            };
        }

        fail_requests(
            &pending_gate,
            &out_gate,
            "BetterRecall was updated while this request ran, so its result is unknown. Check before you send it again.",
            |p| p.started,
        );

        restarts_log.push_back(now);
        restarts += 1;
        last_exit_code = code;
        first = false;
    }
}

fn wait_for_mutex_clear(
    mutex_exists: &dyn Fn() -> bool,
    client_ended: &AtomicBool,
    has_pending: &dyn Fn() -> bool,
    poll: Duration,
    max_wait: Duration,
) -> bool {
    let deadline = Instant::now() + max_wait;
    while mutex_exists() {
        if (client_ended.load(Ordering::Acquire) && !has_pending()) || Instant::now() >= deadline {
            return false;
        }
        thread::sleep(poll);
    }
    true
}

pub const LIST_CHANGED_LINE: &[u8] =
    b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n";

fn initialize_params(line: &[u8]) -> Option<Value> {
    let json = line.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(line);
    serde_json::from_slice::<Value>(json)
        .ok()?
        .get("params")
        .filter(|p| p.is_object())
        .cloned()
}

pub fn reinit_request(protocol_version: &str, client_params: Option<&Value>) -> Vec<u8> {
    let mut params = client_params.cloned().unwrap_or_else(|| {
        serde_json::json!({
            "capabilities": {},
            "clientInfo": { "name": "betterrecall-relay", "version": "1" }
        })
    });
    params["protocolVersion"] = Value::String(protocol_version.to_string());
    let mut line = serde_json::json!({
        "jsonrpc": "2.0",
        "id": REINIT_ID,
        "method": "initialize",
        "params": params
    })
    .to_string()
    .into_bytes();
    line.push(b'\n');
    line
}

fn request_method(line: &[u8]) -> Option<String> {
    let json = line.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(line);
    serde_json::from_slice::<Value>(json)
        .ok()?
        .get("method")?
        .as_str()
        .map(String::from)
}

pub fn restart_needs_list_changed(first: bool, reinit_sent: bool, client_listed: bool) -> bool {
    !first && !reinit_sent && client_listed
}

fn extract_protocol_version(line: &[u8]) -> Option<String> {
    let json = line.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(line);
    let root: Value = serde_json::from_slice(json).ok()?;
    root.get("result")?
        .get("protocolVersion")?
        .as_str()
        .map(String::from)
}

fn send_line(stdin: &mut dyn Write, line: &[u8]) {
    let _ = stdin.write_all(line);
    let _ = stdin.flush();
}

fn write_client<W: Write>(out_gate: &Mutex<W>, line: &[u8]) {
    let mut out = out_gate.lock().unwrap_or_else(|e| e.into_inner());
    let _ = out.write_all(line);
    let _ = out.flush();
}

fn fail_pending<W: Write>(pending_gate: &Mutex<Vec<Pending>>, out_gate: &Mutex<W>, message: &str) {
    fail_requests(pending_gate, out_gate, message, |_| true);
}

fn fail_requests<W: Write>(
    pending_gate: &Mutex<Vec<Pending>>,
    out_gate: &Mutex<W>,
    message: &str,
    which: impl Fn(&Pending) -> bool,
) {
    // LOCK: drain pending_gate and release its lock before acquiring out_gate for client writes.
    let left: Vec<Pending> = {
        let mut guard = pending_gate.lock().unwrap_or_else(|e| e.into_inner());
        guard.extract_if(.., |p| which(p)).collect()
    };
    let encoded_msg = serde_json::to_string(message).expect("string serialize");
    for p in left {
        let reply = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":-32603,\"message\":{}}}}}\n",
            p.raw_id, encoded_msg
        );
        write_client(out_gate, reply.as_bytes());
    }
}

pub fn message_id(line: &[u8], is_request: bool) -> Option<(String, String)> {
    let json = line.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(line);
    let root: Value = serde_json::from_slice(json).ok()?;
    let obj = root.as_object()?;
    let id = obj.get("id")?;
    let method = obj.get("method");
    if is_request {
        if !method.is_some_and(Value::is_string) {
            return None;
        }
    } else if method.is_some() {
        return None;
    }
    match id {
        Value::String(s) => {
            let raw = serde_json::to_string(s).ok()?;
            Some((format!("s:{s}"), raw))
        }
        Value::Number(n) => {
            let raw = n.to_string();
            Some((format!("n:{raw}"), raw))
        }
        _ => None,
    }
}

pub struct LineSplitter<R> {
    stream: R,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    line: Vec<u8>,
}

impl<R: Read> LineSplitter<R> {
    pub const MAX_LINE: usize = 16 * 1024 * 1024;

    pub fn new(stream: R) -> Self {
        Self {
            stream,
            buf: vec![0u8; 16 * 1024],
            start: 0,
            end: 0,
            line: Vec::new(),
        }
    }

    pub fn read_line(&mut self) -> Option<Vec<u8>> {
        loop {
            if self.start < self.end {
                let slice = &self.buf[self.start..self.end];
                if let Some(rel) = slice.iter().position(|&b| b == b'\n') {
                    self.line.extend_from_slice(&slice[..=rel]);
                    self.start += rel + 1;
                    return Some(std::mem::take(&mut self.line));
                }
                self.line.extend_from_slice(slice);
                self.start = 0;
                self.end = 0;
                if self.line.len() >= Self::MAX_LINE {
                    return Some(std::mem::take(&mut self.line));
                }
            }
            match self.stream.read(&mut self.buf) {
                Ok(0) | Err(_) => {
                    return if self.line.is_empty() {
                        None
                    } else {
                        Some(std::mem::take(&mut self.line))
                    };
                }
                Ok(n) => {
                    self.start = 0;
                    self.end = n;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use br_integrity::IntegrityError;

    #[test]
    fn verify_install_outcome_logs_to_integrity_log_s6_7() {
        let _why = br_testwhy::why!("S6-7 (2086149): relay integrity failure was not logged; verify_install_outcome must write a headless entry to integrity.log");
        let dir = std::env::temp_dir().join(format!(
            "br-mcp-s6-7-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let install = PathBuf::from(r"C:\fake\install");
        let err = verify_install_outcome(
            &install,
            &dir,
            CheckOutcome::Failed(IntegrityError::Changed("BetterRecall.Agent.exe".to_string())),
        )
        .expect_err("expected integrity error");
        assert!(matches!(err, StartError::Integrity(_)));
        let log_path = DataPaths::logs_dir(&dir).join("integrity.log");
        let text = std::fs::read_to_string(&log_path).expect("integrity.log written");
        assert!(text.contains("[headless]"));
        assert!(text.contains("BetterRecall.Agent.exe"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_install_outcome_allows_a_changed_file_in_developer_mode() {
        let _why = br_testwhy::why!("F-5 (fddbb27): relay install check ignored Developer Mode; verify_install_outcome must allow changed files only when developer.mode and HKLM flag are active");
        let tmp = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
        let dir = tmp.join(format!(
            "br-mcp-f5-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let settings = DataPaths::settings_file(&dir);
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, r#"{"developer":{"mode":true}}"#).unwrap();
        let install = PathBuf::from(r"C:\fake\install");
        let changed = || CheckOutcome::Failed(IntegrityError::Changed("BetterRecall.Agent.exe".to_string()));
        br_contracts::developer::with_machine_flag_override(true, || {
            verify_install_outcome(&install, &dir, changed()).expect("developer mode allows a changed file");
        });
        br_contracts::developer::with_machine_flag_override(false, || {
            assert!(matches!(
                verify_install_outcome(&install, &dir, changed()),
                Err(StartError::Integrity(_))
            ));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relay_copy_check_logs_and_honours_developer_mode_s17_6_03() {
        let _why = br_testwhy::why!("S17-6-03 (bcd1132): relay self-check skipped integrity.log and Developer Mode; verify_relay_copy must route through enforce_outcome_in");
        let tmp = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
        let dir = tmp.join(format!(
            "br-mcp-s17-6-03-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let install = dir.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let copy = dir.join(InstallLayout::MCP_EXE);
        std::fs::write(&copy, b"relay").unwrap();
        let bad_root = TrustRoot::new(b"not a trust file".to_vec(), b"not a signature".to_vec());

        verify_relay_copy(&install, &dir, None, &copy).expect("no trust root skips the check");

        br_contracts::developer::with_machine_flag_override(false, || {
            assert!(matches!(
                verify_relay_copy(&install, &dir, Some(&bad_root), &copy),
                Err(StartError::Integrity(_))
            ));
        });
        let log_path = DataPaths::logs_dir(&dir).join("integrity.log");
        let text = std::fs::read_to_string(&log_path).expect("integrity.log written");
        assert!(text.contains("[headless]"));

        let settings = DataPaths::settings_file(&dir);
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, r#"{"developer":{"mode":true}}"#).unwrap();
        br_contracts::developer::with_machine_flag_override(true, || {
            verify_relay_copy(&install, &dir, Some(&bad_root), &copy)
                .expect("developer mode allows a changed relay copy");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
