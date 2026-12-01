// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! `betterrecall-mcp.exe`: MCP server (inside install folder) or MCP relay (outside install folder).

use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use br_contracts::{DataPaths, InstallLayout, PipeNames};
use br_core::win32;
use br_integrity::{
    ProgramKind, Purpose, check_copy_of, embedded_trust_root, enforce_or_exit,
    load_startup_trust_with_root,
};
use br_mcp::{
    HostOptions, McpHost, McpPipe, McpServer, RelayConfig, RelayDeps, StartError, is_server_role,
    read_install_record, read_registry_install_path, resolve_install_dir, run_relay,
    start_real_server,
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
    enforce_or_exit(exe_dir, ProgramKind::Headless);

    let home = DataPaths::home();
    let sid = PipeNames::user_sid().unwrap_or_default();
    let pipe_name = PipeNames::mcp(&sid, &home);
    let agent_exe = InstallLayout::full(exe_dir, InstallLayout::AGENT_EXE);
    let setup_mutex = PipeNames::setup_mutex_for(&home);
    let relayed = std::env::var(InstallLayout::MCP_RELAY_ENV).is_ok_and(|v| v == "1");

    let pipe = McpPipe::new(
        pipe_name,
        agent_exe.to_string_lossy().into_owned(),
        setup_mutex,
        relayed,
    );
    let pipe_ref = &pipe;
    let mut server = McpServer::new(|line| pipe_ref.call(line));

    let stdin = BufReader::new(io::stdin());
    let mut stdout = io::stdout().lock();
    let opts = HostOptions {
        on_client_gone: Some(|| std::process::exit(0)),
        ..HostOptions::default()
    };
    McpHost::run(stdin, &mut stdout, &mut server, &pipe, opts)
}

fn run_relay_role(exe_dir: &Path) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // D3: the install record next to this relay copy names the installation placed for its data
    // folder; the registry only names the production one.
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

    // F4: a keyed relay copy must match the install's signed `betterrecall-mcp.exe`. Sweep 9
    // review 5: checked inside the server start, which `run_relay` calls only after its Setup
    // mutex wait, so a relay started mid-upgrade (new manifest, relay copy not yet replaced) is
    // not refused; `run_relay` reports a failure as an integrity error (exit 86).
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
            if let Some(ref v1) = trust_root {
                let trust = load_startup_trust_with_root(
                    v1,
                    &home_for_check,
                    dir,
                    std::time::SystemTime::now(),
                )
                .map_err(|e| {
                    StartError::Integrity(format!(
                        "BetterRecall's files were changed or are damaged ({e}). Reinstall BetterRecall."
                    ))
                })?;
                if let Err(e) =
                    check_copy_of(dir, &trust, Purpose::Startup, InstallLayout::MCP_EXE, &own)
                {
                    return Err(StartError::Integrity(format!(
                        "BetterRecall's files were changed or are damaged ({e}). Reinstall BetterRecall."
                    )));
                }
            }
            start_real_server(dir, &forward_args)
        },
        config: RelayConfig::default(),
    });
    outcome.exit_code
}
