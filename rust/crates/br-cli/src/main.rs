// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! `betterrecall.exe`: CLI client for BetterRecall's public IPC pipe.

use std::io::{self, BufRead, IsTerminal, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use br_cli::{CliEnv, PipeCliConnection, run_cli, run_mcp_cli};
use br_contracts::{DataPaths, InstallLayout, PipeNames};
use br_core::{AgentPresence, CancelSource, PipeClient, SettingsStore};
use br_integrity::{ProgramKind, enforce_or_exit};
use br_mcp_clients::{ClientEnv, McpTarget};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::core::BOOL;

static CTRL_C_SOURCE: OnceLock<CancelSource> = OnceLock::new();

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> BOOL {
    if let Some(src) = CTRL_C_SOURCE.get() {
        src.cancel();
    }
    BOOL(1)
}

fn install_ctrl_c_handler() -> br_core::CancelToken {
    let src = CTRL_C_SOURCE.get_or_init(CancelSource::new);
    let _ = unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), true) };
    src.token()
}

fn main() {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    enforce_or_exit(&exe_dir, ProgramKind::Headless);

    let args: Vec<String> = std::env::args().skip(1).collect();
    let home = DataPaths::home();

    if args.len() == 1 && (args[0] == "--version" || args[0] == "-V") {
        let mut stdout = io::stdout().lock();
        let _ = writeln!(stdout, "{}", br_cli::version_text(br_integrity::startup_signed_by().as_deref()));
        std::process::exit(0);
    }

    if args.first().is_some_and(|a| a.eq_ignore_ascii_case("os-check")) {
        // OS Integrity (0.4.2 item 1): read-only, local, no agent or admin rights needed.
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

    if args.first().is_some_and(|a| a.eq_ignore_ascii_case("os-fix")) {
        // OS Integrity fix helper (0.4.2 item 1): started elevated by the UI through UAC, after the
        // install integrity check above; changes only what --items names, or replays one undo log.
        let mut stdout = io::stdout().lock();
        let mut stderr = io::stderr().lock();
        let code = br_cli::run_os_fix(
            &args[1..],
            br_cli::OsFixEnv {
                provider: &br_osintegrity::WindowsProvider,
                writer: &br_osintegrity::WindowsWriter,
                elevated: br_osintegrity::fix::process_is_elevated(),
                now: std::time::SystemTime::now(),
                stdout: &mut stdout,
                stderr: &mut stderr,
            },
        );
        std::process::exit(code);
    }

    if args.first().is_some_and(|a| a.eq_ignore_ascii_case("mcp")) {
        let mut stdout = io::stdout().lock();
        let mut stderr = io::stderr().lock();
        let Some(client_env) = ClientEnv::from_system() else {
            let _ = writeln!(stderr, "could not determine USERPROFILE or APPDATA");
            std::process::exit(1);
        };
        // Same relay and BETTERRECALL_HOME rule as the UI's MCP page (sweep 9 D1).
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
                match stdin.read_line(&mut line) {
                    Ok(0) | Err(_) => None,
                    Ok(_) => Some(line),
                }
            },
            stdout: &mut stdout,
            stderr: &mut stderr,
            _marker: PhantomData,
        },
    );

    std::process::exit(code);
}
