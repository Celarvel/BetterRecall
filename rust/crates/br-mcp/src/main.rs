// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! `betterrecall-mcp.exe`: MCP server (inside install folder) or MCP relay (outside install folder).

use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use br_contracts::{DataPaths, InstallLayout, PipeNames};
use br_core::win32;
use br_integrity::{ProgramKind, embedded_trust_root, enforce_or_exit};
use br_mcp::{
    HostOptions, McpHost, McpPipe, McpServer, RelayConfig, RelayDeps, is_server_role,
    read_install_record, read_registry_install_path, resolve_install_dir, run_relay,
    start_real_server, verify_relay_copy,
};

fn main() {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    let code = if is_server_role(&exe_dir) {
        run_server(&exe_dir)
    } else {
        run_relay_role(&exe_dir)
    };
    std::process::exit(code);
}

fn run_server(exe_dir: &Path) -> i32 {
    // PRIVACY: refuse to serve MCP requests if the install integrity manifest check fails.
    enforce_or_exit(exe_dir, ProgramKind::Headless);

    let home = DataPaths::home();
    let sid = PipeNames::user_sid().unwrap_or_default();
    let pipe_name = PipeNames::mcp(&sid, &home);
    let agent_exe = InstallLayout::full(exe_dir, InstallLayout::AGENT_EXE);
    let setup_mutex = PipeNames::setup_mutex_for(&home);
    let relayed = std::env::var(InstallLayout::MCP_RELAY_ENV).is_ok_and(|v| v == "1");

    let mut pipe = McpPipe::new(
        pipe_name,
        agent_exe.to_string_lossy().into_owned(),
        setup_mutex,
        relayed,
    );
    if relayed && std::env::var_os(InstallLayout::MCP_STARTED_ENV).is_some() {
        pipe = pipe.with_started_note(|line| {
            let mut out = io::stdout();
            let _ = writeln!(out, "{line}").and_then(|()| out.flush());
        });
    }
    let pipe = Arc::new(pipe);
    let mut server = McpServer::new(|line| pipe.call(line));
    let beside = Arc::clone(&pipe);

    let stdin = BufReader::new(io::stdin());
    // LOCK: not locked for the whole run, because the threads of the calls write their started note to it.
    let mut stdout = io::stdout();
    let opts = HostOptions {
        on_client_gone: Some(|| std::process::exit(0)),
        ..HostOptions::default()
    };
    McpHost::run_with(stdin, &mut stdout, &mut server, &*pipe, opts, Some(Arc::new(move |key, line| beside.call_beside(key, line))))
}

fn run_relay_role(exe_dir: &Path) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (install_dir, forward_args) = match resolve_install_dir(
        &args,
        || read_install_record(exe_dir).or_else(read_registry_install_path),
        InstallLayout::default_install_dir,
    ) {
        Ok(pair) => pair,
        Err(msg) => {
            eprintln!("betterrecall-mcp: {msg}");
            return 1;
        }
    };

    let trust_root = embedded_trust_root();
    let own = std::env::current_exe().unwrap_or_else(|_| exe_dir.join(InstallLayout::MCP_EXE));
    let home = DataPaths::home();
    let setup_mutex = PipeNames::setup_mutex_for(&home);
    let home_for_check = home.clone();
    let outcome = run_relay(RelayDeps {
        client_in: io::stdin(),
        client_out: io::stdout(),
        stderr: io::stderr(),
        install_dir,
        mutex_exists: move || win32::mutex_exists(&setup_mutex),
        start_child: move |dir: &Path| {
            // PRIVACY: verify this relay binary against the install's signed manifest before starting the MCP server.
            verify_relay_copy(dir, &home_for_check, trust_root.as_ref(), &own)?;
            start_real_server(dir, &forward_args)
        },
        config: RelayConfig::default(),
    });
    outcome.exit_code
}
