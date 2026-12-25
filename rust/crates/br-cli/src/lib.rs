// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! BetterRecall CLI (`betterrecall.exe`): sends one command on the public IPC pipe, handles
//! single-connection two-step purge (`--yes` or console prompt), and streams `subscribe` lines.

pub mod wiki;

use std::io::Write;

use br_contracts::gate_names::{ends_with_json, gate_rule_wire};
use br_contracts::{Envelope, LineError};
use br_core::ipc::read_access;
use br_core::{CancelToken, CliPurge, CliPurgeOptions, PipeClient, PipeConnectResult};
use br_mcp_clients::{Change, ChangeKind, ClientEnv, ClientKind, EntryState, McpTarget};

pub const USAGE: &str = "Usage: betterrecall ipc <words...>\n       betterrecall mcp <clients|add <id>|remove <id>|snippet <id>>\n       betterrecall os-check [--json]\n       betterrecall wiki [<page> [section]|--search <words...>]\n       betterrecall --version";

pub fn version_text(signed_by: Option<&str>) -> String {
    let signer = match signed_by.filter(|s| !s.trim().is_empty()) {
        Some(s) => format!("Signed by {s}"),
        None => "Unsigned build".to_string(),
    };
    format!("BetterRecall {}\n{signer}", env!("CARGO_PKG_VERSION"))
}

pub fn os_check_text(
    report: &br_osintegrity::Report,
    ignore: &br_osintegrity::IgnoreList,
) -> (String, i32) {
    use br_osintegrity::{CHECKS, Outcome, Severity};
    use std::fmt::Write as _;
    let mut out = String::new();
    let (mut crit, mut warn) = (0u32, 0u32);
    for r in &report.results {
        let title = CHECKS
            .iter()
            .find(|c| c.id == r.check)
            .map_or("", |c| c.title);
        match &r.outcome {
            Outcome::Clean => {
                let _ = writeln!(out, "ok           {:<22} {title}", r.check);
            }
            Outcome::NotPresent => {
                let _ = writeln!(out, "not present  {:<22} {title}", r.check);
            }
            Outcome::NotChecked(why) => {
                let _ = writeln!(out, "not checked  {:<22} {title} ({why})", r.check);
            }
            Outcome::Findings(v) => {
                for f in v {
                    let ignored = ignore.is_ignored(f);
                    let sev = match f.severity {
                        Severity::Critical => "CRITICAL",
                        Severity::Warning => "warning",
                        Severity::Info => "info",
                    };
                    if !ignored {
                        match f.severity {
                            Severity::Critical => crit += 1,
                            Severity::Warning => warn += 1,
                            Severity::Info => {}
                        }
                    }
                    let _ = writeln!(
                        out,
                        "{:<12} {:<22} {}: {}{}",
                        sev,
                        r.check,
                        f.title,
                        f.detail,
                        if ignored { " (ignored)" } else { "" }
                    );
                }
            }
        }
    }
    let _ = writeln!(
        out,
        "{} checks in {} ms: {crit} critical, {warn} warnings open.",
        report.results.len(),
        report.elapsed_ms
    );
    if crit > 0 {
        let _ = writeln!(
            out,
            "Someone may be able to open your BetterRecall data. See Settings > OS Integrity."
        );
    }
    let code = if crit > 0 {
        2
    } else if warn > 0 {
        1
    } else {
        0
    };
    (out, code)
}

pub const ERR_NOT_TRUSTED: &str = "err BetterRecall not trusted";

pub trait CliConnection {
    fn request(&mut self, line: &str) -> Result<Option<String>, LineError>;
    fn read_line(&mut self) -> Result<Option<String>, LineError>;
}

pub struct PipeCliConnection<'a> {
    client: PipeClient,
    ct: &'a CancelToken,
}

impl<'a> PipeCliConnection<'a> {
    pub fn new(client: PipeClient, ct: &'a CancelToken) -> Self {
        Self { client, ct }
    }
}

impl CliConnection for PipeCliConnection<'_> {
    fn request(&mut self, line: &str) -> Result<Option<String>, LineError> {
        self.client.request(line, self.ct)
    }

    fn read_line(&mut self) -> Result<Option<String>, LineError> {
        self.client.read_line(self.ct)
    }
}

pub struct CliEnv<'a, C, ConnFn, PresFn, ReadFn, W1, W2> {
    pub connect: ConnFn,
    pub not_answering: PresFn,
    pub interactive: bool,
    pub read_answer: ReadFn,
    pub wait: &'a dyn Fn() -> bool,
    pub stdout: &'a mut W1,
    pub stderr: &'a mut W2,
    pub _marker: std::marker::PhantomData<C>,
}

pub const WAIT_TRIES: usize = 60;
pub const NOTE_WAITING: &str = "BetterRecall is asking you whether this program may read your history. Waiting up to 60 seconds for your answer.";

fn is_pending(response: &str) -> bool {
    matches!(Envelope::parse(response), Ok((false, _, Some(e))) if e == read_access::ERR_PENDING)
}

// PRIVACY: the agent decides; this only asks the same question again while the user answers.
fn request_when_allowed<C: CliConnection, W: Write>(
    client: &mut C,
    line: &str,
    wait: &dyn Fn() -> bool,
    stderr: &mut W,
) -> Option<String> {
    let mut response = client.request(line).ok().flatten()?;
    if !is_pending(&response) {
        return Some(response);
    }
    let _ = writeln!(stderr, "{NOTE_WAITING}");
    let _ = stderr.flush();
    for _ in 0..WAIT_TRIES {
        if !wait() {
            break;
        }
        response = client.request(line).ok().flatten()?;
        if !is_pending(&response) {
            break;
        }
    }
    Some(response)
}

fn is_stream(line: &str) -> bool {
    let mut words = line.split_whitespace().map(str::to_ascii_lowercase);
    match words.next().as_deref() {
        Some("subscribe") => true,
        Some("gate") => words.next().as_deref() == Some("subscribe"),
        _ => false,
    }
}

fn request_line(words: &[String]) -> String {
    let runs_rule = words.len() > 2
        && words[0].eq_ignore_ascii_case("gate")
        && words[1].eq_ignore_ascii_case("run");
    let mut out = words.to_vec();
    if runs_rule
        && words[2].contains(char::is_whitespace)
        && !words[2].starts_with('"')
        && !ends_with_json(&words[2])
    {
        out[2] = gate_rule_wire(&words[2]);
    }
    out.join(" ")
}

pub fn run_cli<C, ConnFn, PresFn, ReadFn, W1, W2>(
    args: &[String],
    env: CliEnv<'_, C, ConnFn, PresFn, ReadFn, W1, W2>,
) -> i32
where
    C: CliConnection,
    ConnFn: FnOnce() -> (PipeConnectResult, Option<C>),
    PresFn: FnOnce() -> (&'static str, i32),
    ReadFn: FnMut() -> Option<String>,
    W1: Write,
    W2: Write,
{
    if args.len() < 2 || !args[0].eq_ignore_ascii_case("ipc") {
        let _ = writeln!(env.stderr, "{USAGE}");
        return 1;
    }

    let mut words: Vec<String> = args[1..].to_vec();
    let purge = CliPurge::applies(&words);
    let yes = purge && CliPurge::take_yes(&mut words);
    let line = request_line(&words);

    let (result, client) = (env.connect)();
    if result == PipeConnectResult::NotRunning {
        let (msg, exit) = (env.not_answering)();
        let _ = writeln!(env.stdout, "{msg}");
        return exit;
    }
    // PRIVACY: refuse to send any command unless the pipe server passed executable trust verification.
    let Some(mut client) = client else {
        let _ = writeln!(env.stdout, "{ERR_NOT_TRUSTED}");
        return 2;
    };
    if result != PipeConnectResult::Ok {
        let _ = writeln!(env.stdout, "{ERR_NOT_TRUSTED}");
        return 2;
    }

    if purge {
        let mut early = Some(request_when_allowed(&mut client, &line, env.wait, env.stderr));
        return CliPurge::run(CliPurgeOptions {
            request: |l: &str| match early.take() {
                Some(preview) if l == line => preview,
                _ => client.request(l).ok().flatten(),
            },
            preview_line: &line,
            yes,
            interactive: env.interactive,
            read_answer: env.read_answer,
            output: env.stdout,
            prompt: env.stderr,
        });
    }

    let response = match request_when_allowed(&mut client, &line, env.wait, env.stderr) {
        Some(r) => r,
        None => {
            let _ = writeln!(env.stderr, "{}", CliPurge::LOST);
            return 1;
        }
    };
    let _ = writeln!(env.stdout, "{response}");
    let ok = match Envelope::parse(&response) {
        Ok((ok, _, _)) => ok,
        Err(_) => return 1,
    };
    if !ok {
        if words.len() >= 2
            && words[0].eq_ignore_ascii_case("purge")
            && words[1].eq_ignore_ascii_case("confirm")
        {
            let _ = writeln!(env.stderr, "{}", CliPurge::HINT_CONFIRM);
        }
        return 1;
    }

    if is_stream(&line) {
        while let Ok(Some(next)) = client.read_line() {
            if writeln!(env.stdout, "{next}").is_err() || env.stdout.flush().is_err() {
                break;
            }
        }
    }
    0
}

fn change_verb(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "added",
        ChangeKind::Updated => "updated",
        ChangeKind::Unchanged => "unchanged",
        ChangeKind::Removed => "removed",
        ChangeKind::NotPresent => "not present",
    }
}

fn write_change<W: Write>(stdout: &mut W, id: &str, change: &Change) {
    let _ = writeln!(
        stdout,
        "{id}: {} {}{}",
        change_verb(change.kind),
        change.path.display(),
        change.backup_note().unwrap_or_default()
    );
}

pub fn run_mcp_cli<W1, W2>(
    args: &[String],
    client_env: &ClientEnv,
    target: &McpTarget,
    stdout: &mut W1,
    stderr: &mut W2,
) -> i32
where
    W1: Write,
    W2: Write,
{
    let relay = target.relay();
    let server_env = target.server_env();
    let Some(sub) = args.first().map(String::as_str) else {
        let _ = writeln!(stderr, "{USAGE}");
        return 1;
    };

    if sub.eq_ignore_ascii_case("clients") && args.len() == 1 {
        if let Err(e) = target.check_relay() {
            let _ = writeln!(stderr, "warning: {e}");
        }
        for c in br_mcp_clients::list(client_env, relay, server_env) {
            let detected = if c.detected { "yes" } else { "no" };
            let state = match &c.state {
                EntryState::Absent => "absent".to_string(),
                EntryState::Present { matches: true, .. } => "present".to_string(),
                EntryState::Present { matches: false, .. } => "outdated".to_string(),
                EntryState::Unknown => "snippet".to_string(),
                EntryState::Unreadable(msg) => format!("unreadable ({msg})"),
            };
            let target = match &c.kind {
                ClientKind::File { path, .. } => path.display().to_string(),
                ClientKind::Snippet => "snippet".to_string(),
            };
            let _ = writeln!(
                stdout,
                "{}\t{}\tdetected={detected}\tstate={state}\t{target}",
                c.id, c.name
            );
        }
        return 0;
    }

    if sub.eq_ignore_ascii_case("add") && args.len() == 2 {
        let id = &args[1];
        return match br_mcp_clients::add_for(client_env, id, target) {
            Ok(change) => {
                write_change(stdout, id, &change);
                0
            }
            Err(e) => {
                let _ = writeln!(stderr, "{e}");
                1
            }
        };
    }

    if sub.eq_ignore_ascii_case("remove") && args.len() == 2 {
        let id = &args[1];
        return match br_mcp_clients::remove(client_env, id) {
            Ok(change) => {
                write_change(stdout, id, &change);
                0
            }
            Err(e) => {
                let _ = writeln!(stderr, "{e}");
                1
            }
        };
    }

    if sub.eq_ignore_ascii_case("snippet") && args.len() == 2 {
        let id = &args[1];
        return match br_mcp_clients::snippet(client_env, id, relay, server_env) {
            Ok(snip) => {
                if let Some(cmd) = &snip.command {
                    let _ = writeln!(stdout, "Command: {cmd}");
                }
                let _ = writeln!(stdout, "Target: {}", snip.target_hint);
                let _ = writeln!(stdout, "{}", snip.text);
                0
            }
            Err(e) => {
                let _ = writeln!(stderr, "{e}");
                1
            }
        };
    }

    let _ = writeln!(stderr, "{USAGE}");
    1
}

#[cfg(test)]
mod version_tests {
    use super::version_text;

    #[test]
    fn version_names_the_signer() {
        let _why = br_testwhy::why!("documented: --version prints Signed by <owner> or Unsigned build (agents.md 3.7); format drift breaks release signer inspection");
        let t = version_text(Some("Jane Doe (@jdoe)"));
        assert!(t.starts_with("BetterRecall "));
        assert!(t.ends_with("\nSigned by Jane Doe (@jdoe)"));
        assert!(version_text(None).ends_with("\nUnsigned build"));
    }
}
