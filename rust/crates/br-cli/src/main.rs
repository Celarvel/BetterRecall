// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! `betterrecall.exe`: CLI client for BetterRecall's public IPC pipe.

use std::io::{self, BufRead, IsTerminal, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use br_cli::{CliEnv, PipeCliConnection, run_cli, run_mcp_cli};
use br_contracts::{DataPaths, InstallLayout, PipeNames};
use br_core::{AgentPresence, CancelSource, PipeClient, SettingsStore};
use br_integrity::{ProgramKind, enforce_or_exit};
use br_mcp_clients::{ClientEnv, McpTarget};
use windows::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows::core::BOOL;

static CTRL_C_SOURCE: OnceLock<CancelSource> = OnceLock::new();
static AT_PROMPT: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> BOOL {
    if AT_PROMPT.load(Ordering::Acquire) {
        return BOOL(0);
    }
    if let Some(src) = CTRL_C_SOURCE.get() {
        src.cancel();
    }
    BOOL(1)
}

fn install_ctrl_c_handler() -> br_core::CancelToken {
    let src = CTRL_C_SOURCE.get_or_init(CancelSource::new);
    // SAFETY: ctrl_handler has the Win32 PHANDLER_ROUTINE signature, lives for the process lifetime, and only reads OnceLock.
    let _ = unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), true) };
    src.token()
}

fn console_width() -> usize {
    let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
    // SAFETY: info is a valid stack value; GetConsoleScreenBufferInfo fails for a file or a pipe and leaves it unused.
    let read = unsafe { GetStdHandle(STD_OUTPUT_HANDLE).and_then(|h| GetConsoleScreenBufferInfo(h, &mut info)) };
    match read {
        Ok(()) => usize::try_from(i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left)).unwrap_or(br_wiki::ascii::DEFAULT_WIDTH),
        Err(_) => br_wiki::ascii::DEFAULT_WIDTH,
    }
}

fn main() {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    // PRIVACY: refuse to run if the install integrity manifest check fails, so a tampered CLI cannot talk to the agent.
    enforce_or_exit(&exe_dir, ProgramKind::Headless);

    let args: Vec<String> = std::env::args().skip(1).collect();
    let home = DataPaths::home();

    if args.len() == 1 && (args[0] == "--version" || args[0] == "-V") {
        let mut stdout = io::stdout().lock();
        let _ = writeln!(stdout, "{}", br_cli::version_text(br_integrity::startup_signed_by().as_deref()));
        std::process::exit(0);
    }

    if args.first().is_some_and(|a| a.eq_ignore_ascii_case("os-check")) {
        let json = args.len() == 2 && args[1] == "--json";
        if args.len() > 2 || (args.len() == 2 && !json) {
            let _ = writeln!(io::stderr(), "{}", br_cli::USAGE);
            std::process::exit(1);
        }
        let report = br_osintegrity::run_all(
            &br_osintegrity::WindowsProvider,
            std::time::Duration::from_secs(60),
        );
        let ignore = br_osintegrity::IgnoreList::load(
            &home.join("os-integrity").join("ignored.json"),
        );
        let (text, code) = br_cli::os_check_text(&report, &ignore);
        let mut stdout = io::stdout().lock();
        if json {
            let _ = writeln!(stdout, "{}", serde_json::to_string(&report).unwrap_or_default());
        } else {
            let _ = write!(stdout, "{text}");
        }
        std::process::exit(code);
    }

    if args.first().is_some_and(|a| a.eq_ignore_ascii_case("wiki")) {
        let mut stdout = io::stdout().lock();
        let mut stderr = io::stderr().lock();
        let code = br_cli::wiki::run_wiki_cli(&args[1..], console_width(), &mut stdout, &mut stderr);
        std::process::exit(code);
    }

    if args.first().is_some_and(|a| a.eq_ignore_ascii_case("mcp")) {
        let mut stdout = io::stdout().lock();
        let mut stderr = io::stderr().lock();
        let Some(client_env) = ClientEnv::from_system() else {
            let _ = writeln!(stderr, "could not determine USERPROFILE or APPDATA");
            std::process::exit(1);
        };
        let target = McpTarget::for_home(&home);
        let code = run_mcp_cli(&args[1..], &client_env, &target, &mut stdout, &mut stderr);
        std::process::exit(code);
    }

    let settings = SettingsStore::read_only(&home);
    let sid = PipeNames::user_sid().unwrap_or_default();
    let pipe = PipeNames::public(&settings.ipc.pipe_name, &sid, &home);
    let agent_exe = InstallLayout::full(&exe_dir, InstallLayout::AGENT_EXE);
    let agent_exe_str = agent_exe.to_string_lossy().into_owned();

    let ct = install_ctrl_c_handler();
    let interactive = io::stdin().is_terminal();

    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();

    let code = run_cli(
        &args,
        CliEnv {
            connect: || {
                let (res, client) = PipeClient::connect(&pipe, &agent_exe_str, 1000, &ct);
                (res, client.map(|c| PipeCliConnection::new(c, &ct)))
            },
            not_answering: || AgentPresence::not_answering(&home, settings.ipc.enabled),
            interactive,
            read_answer: || {
                let mut line = String::new();
                let mut stdin = io::stdin().lock();
                AT_PROMPT.store(true, Ordering::Release);
                let read = stdin.read_line(&mut line);
                AT_PROMPT.store(false, Ordering::Release);
                match read {
                    Ok(0) | Err(_) => None,
                    Ok(_) => Some(line),
                }
            },
            wait: &|| {
                std::thread::sleep(std::time::Duration::from_secs(1));
                !ct.is_cancelled()
            },
            stdout: &mut stdout,
            stderr: &mut stderr,
            _marker: PhantomData,
        },
    );

    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_c_at_the_purge_prompt_ends_the_program_c13() {
        let _why = br_testwhy::why!("0.7.1 C13: Ctrl+C at the purge prompt was swallowed and a typed yes then failed without a word; at the prompt the handler leaves Ctrl+C to Windows, which ends the program, elsewhere it cancels the request");
        let ct = CTRL_C_SOURCE.get_or_init(CancelSource::new).token();
        AT_PROMPT.store(true, Ordering::Release);
        // SAFETY: ctrl_handler only reads process statics and takes a plain integer.
        assert!(!unsafe { ctrl_handler(0) }.as_bool());
        assert!(!ct.is_cancelled());
        AT_PROMPT.store(false, Ordering::Release);
        // SAFETY: ctrl_handler only reads process statics and takes a plain integer.
        assert!(unsafe { ctrl_handler(0) }.as_bool());
        assert!(ct.is_cancelled());
    }
}
