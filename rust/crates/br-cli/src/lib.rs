// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! BetterRecall CLI (`betterrecall.exe`): sends one command on the public IPC pipe, handles
//! single-connection two-step purge (`--yes` or console prompt), and streams `subscribe` lines.

use std::io::Write;

use br_contracts::{Envelope, LineError};
use br_core::{CancelToken, CliPurge, CliPurgeOptions, PipeClient, PipeConnectResult};
use br_mcp_clients::{Change, ChangeKind, ClientEnv, ClientKind, EntryState, McpTarget};

/// Usage text written to stderr when arguments do not match a known command.
pub const USAGE: &str = "Usage: betterrecall ipc <words...>\n       betterrecall mcp <clients|add <id>|remove <id>|snippet <id>>\n       betterrecall os-check [--json]\n       betterrecall os-fix --home <data folder> --items <check>:<fingerprint>[,<check>:<fingerprint>...]\n       betterrecall os-fix --home <data folder> --undo <backup-YYYYMMDDTHHMMSSZ>\n       betterrecall --version";

/// What `betterrecall os-fix` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OsFixAction {
    /// Fix these findings (check id and value fingerprint, lowercase hex).
    Fix(Vec<(br_osintegrity::CheckId, String)>),
    /// Undo the backup folder with this name under `<home>\os-integrity`.
    Undo(String),
}

/// Parsed `betterrecall os-fix` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsFixArgs {
    pub home: std::path::PathBuf,
    pub action: OsFixAction,
}

fn parse_fix_item(item: &str) -> Result<(br_osintegrity::CheckId, String), String> {
    let (check, fp) = item
        .split_once(':')
        .ok_or_else(|| format!("item '{item}' is not <check>:<fingerprint>"))?;
    let check: br_osintegrity::CheckId = check.trim().parse()?;
    let fp = fp.trim();
    if fp.len() != 64 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("fingerprint for {check} must be 64 hex characters"));
    }
    Ok((check, fp.to_ascii_lowercase()))
}

/// Parses the arguments after `os-fix`. `--home` must be an existing folder; exactly one of
/// `--items` and `--undo` is required.
pub fn parse_os_fix_args(args: &[String]) -> Result<OsFixArgs, String> {
    let (mut home, mut items, mut undo) = (None, None, None);
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let slot = match flag.to_ascii_lowercase().as_str() {
            "--home" => &mut home,
            "--items" => &mut items,
            "--undo" => &mut undo,
            _ => return Err(format!("unknown argument '{flag}'")),
        };
        let value = it.next().ok_or_else(|| format!("{flag} needs a value"))?;
        if slot.replace(value.clone()).is_some() {
            return Err(format!("{flag} given twice"));
        }
    }
    let home = std::path::PathBuf::from(home.ok_or("--home is required")?);
    if !home.is_dir() {
        return Err(format!(
            "--home {} is not an existing folder",
            home.display()
        ));
    }
    let action = match (items, undo) {
        (Some(list), None) => {
            let mut wanted = Vec::new();
            for item in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let pair = parse_fix_item(item)?;
                if !wanted.contains(&pair) {
                    wanted.push(pair);
                }
            }
            if wanted.is_empty() {
                return Err("--items lists no findings".to_string());
            }
            OsFixAction::Fix(wanted)
        }
        (None, Some(name)) => {
            if !br_osintegrity::fix::is_backup_folder_name(&name) {
                return Err(format!(
                    "'{name}' is not a backup folder name (backup-YYYYMMDDTHHMMSSZ)"
                ));
            }
            OsFixAction::Undo(name)
        }
        _ => return Err("give exactly one of --items and --undo".to_string()),
    };
    Ok(OsFixArgs { home, action })
}

/// Dependencies for [`run_os_fix`]: the real helper passes `WindowsProvider`, `WindowsWriter`
/// and the token elevation; tests pass fakes.
pub struct OsFixEnv<'a> {
    pub provider: &'a dyn br_osintegrity::SystemProvider,
    pub writer: &'a dyn br_osintegrity::SystemWriter,
    pub elevated: bool,
    pub now: std::time::SystemTime,
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
}

/// `betterrecall os-fix`: exit 0 everything applied (or undone), 1 something failed or was not
/// fixed, 2 bad arguments, 3 not elevated.
pub fn run_os_fix(args: &[String], env: OsFixEnv<'_>) -> i32 {
    let parsed = match parse_os_fix_args(args) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(env.stderr, "os-fix: {e}\n{USAGE}");
            return 2;
        }
    };
    if !env.elevated {
        let _ = writeln!(
            env.stderr,
            "os-fix: needs administrator rights; start it from BetterRecall's Fix button (UAC prompt) or an elevated prompt. Nothing changed."
        );
        return 3;
    }
    match parsed.action {
        OsFixAction::Fix(wanted) => os_fix_items(&parsed.home, &wanted, env),
        OsFixAction::Undo(name) => os_fix_undo(&parsed.home, &name, env),
    }
}

fn os_fix_items(
    home: &std::path::Path,
    wanted: &[(br_osintegrity::CheckId, String)],
    env: OsFixEnv<'_>,
) -> i32 {
    let plans = br_osintegrity::plan(env.provider, wanted);
    let mut code = 0;
    for (check, fp) in wanted {
        if !plans
            .iter()
            .any(|p| p.check == *check && p.fingerprint == *fp)
        {
            code = 1;
            let _ = writeln!(
                env.stdout,
                "skipped  {check}:{fp} (value changed, already fixed, or no automatic fix)"
            );
        }
    }
    if plans.is_empty() {
        let _ = writeln!(env.stdout, "Nothing changed.");
        return 1;
    }
    let dir = match br_osintegrity::fix::create_backup_folder(home, env.now) {
        Ok(d) => d,
        Err(e) => {
            let _ = writeln!(
                env.stderr,
                "os-fix: backup folder could not be created: {e}. Nothing changed."
            );
            return 1;
        }
    };
    let report = br_osintegrity::apply(env.writer, &plans, &dir);
    for r in &report.plans {
        let summary = r.summary.join("; ");
        if r.applied {
            let _ = writeln!(env.stdout, "fixed    {:<22} {summary}", r.check);
        } else {
            code = 1;
            let _ = writeln!(
                env.stdout,
                "FAILED   {:<22} {summary}: {}",
                r.check,
                r.message.as_deref().unwrap_or("unknown error")
            );
        }
    }
    let _ = writeln!(env.stdout, "Restore point: {}", report.restore_point);
    let _ = writeln!(env.stdout, "Backup: {}", dir.display());
    if report.restart_needed() {
        let _ = writeln!(env.stdout, "Restart Windows to finish.");
    }
    code
}

fn os_fix_undo(home: &std::path::Path, name: &str, env: OsFixEnv<'_>) -> i32 {
    let dir = home.join("os-integrity").join(name);
    if !dir.join(br_osintegrity::fix::UNDO_FILE).is_file() {
        let _ = writeln!(
            env.stderr,
            "os-fix: no undo log in {}\n{USAGE}",
            dir.display()
        );
        return 2;
    }
    let report = br_osintegrity::undo(env.writer, &dir);
    for s in &report.steps {
        match &s.message {
            None => {
                let _ = writeln!(env.stdout, "restored {:<22} {}", s.check, s.what);
            }
            Some(m) => {
                let _ = writeln!(env.stdout, "FAILED   {:<22} {}: {m}", s.check, s.what);
            }
        }
    }
    if let Some(e) = &report.error {
        let _ = writeln!(env.stdout, "Undo not finished: {e}");
    }
    if let Some(to) = &report.renamed_to {
        let _ = writeln!(
            env.stdout,
            "Undone. Backup folder renamed to {}",
            to.display()
        );
    }
    if report.ok() { 0 } else { 1 }
}

/// `betterrecall --version` text: the version, then who signed the installed build (plan 0.4.2
/// section 6) or that the build is unsigned (dev builds skip the integrity check).
pub fn version_text(signed_by: Option<&str>) -> String {
    let signer = match signed_by.filter(|s| !s.trim().is_empty()) {
        Some(s) => format!("Signed by {s}"),
        None => "Unsigned build".to_string(),
    };
    format!("BetterRecall {}\n{signer}", env!("CARGO_PKG_VERSION"))
}

/// `betterrecall os-check` text and exit code: 0 nothing open, 1 open warnings only, 2 an open
/// critical finding. Ignored findings (Settings > OS Integrity) are listed but do not count.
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

/// Line written to stdout when the agent fails the client trust check.
pub const ERR_NOT_TRUSTED: &str = "err BetterRecall not trusted";

/// Transport seam for the CLI so argument grammar, purge flow, and exit codes can be unit-tested.
pub trait CliConnection {
    fn request(&mut self, line: &str) -> Result<Option<String>, LineError>;
    fn read_line(&mut self) -> Result<Option<String>, LineError>;
}

/// Real named-pipe connection wrapping [`PipeClient`].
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

/// Dependencies for [`run_cli`].
pub struct CliEnv<'a, C, ConnFn, PresFn, ReadFn, W1, W2> {
    pub connect: ConnFn,
    pub not_answering: PresFn,
    pub interactive: bool,
    pub read_answer: ReadFn,
    pub stdout: &'a mut W1,
    pub stderr: &'a mut W2,
    pub _marker: std::marker::PhantomData<C>,
}

/// Runs the CLI command grammar and returns the process exit code (0, 1, 2, or 3).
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
    let line = words.join(" ");

    let (result, client) = (env.connect)();
    if result == PipeConnectResult::NotRunning {
        let (msg, exit) = (env.not_answering)();
        let _ = writeln!(env.stdout, "{msg}");
        return exit;
    }
    let Some(mut client) = client else {
        let _ = writeln!(env.stdout, "{ERR_NOT_TRUSTED}");
        return 2;
    };
    if result != PipeConnectResult::Ok {
        let _ = writeln!(env.stdout, "{ERR_NOT_TRUSTED}");
        return 2;
    }

    if purge {
        return CliPurge::run(CliPurgeOptions {
            request: |l: &str| client.request(l).ok().flatten(),
            preview_line: &line,
            yes,
            interactive: env.interactive,
            read_answer: env.read_answer,
            output: env.stdout,
            prompt: env.stderr,
        });
    }

    let response = match client.request(&line) {
        Ok(Some(r)) => r,
        _ => return 1,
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

    // subscribe turns the connection into a stream: print every line until the agent closes it or Ctrl+C.
    let trimmed = line.trim_start();
    if trimmed.len() >= 9
        && trimmed.is_char_boundary(9)
        && trimmed[..9].eq_ignore_ascii_case("subscribe")
    {
        while let Ok(Some(next)) = client.read_line() {
            let _ = writeln!(env.stdout, "{next}");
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

/// `<id>: <verb> <path>`, plus the backup note only when this change wrote or reused one (D5).
fn write_change<W: Write>(stdout: &mut W, id: &str, change: &Change) {
    let _ = writeln!(
        stdout,
        "{id}: {} {}{}",
        change_verb(change.kind),
        change.path.display(),
        change.backup_note().unwrap_or_default()
    );
}

/// Runs the local `betterrecall mcp <subcommand>` grammar without connecting to the IPC pipe.
/// `args` is the slice of arguments after `"mcp"`; `target` names the relay and the
/// `BETTERRECALL_HOME` rule for this data folder. `add` refuses a relay that cannot serve the
/// folder (D3); `clients` warns about it on stderr. Returns 0 on success and 1 on error.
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
        let t = version_text(Some("Jane Doe (@jdoe)"));
        assert!(t.starts_with("BetterRecall "));
        assert!(t.ends_with("\nSigned by Jane Doe (@jdoe)"));
        assert!(version_text(None).ends_with("\nUnsigned build"));
    }
}
