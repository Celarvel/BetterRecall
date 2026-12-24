// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Runs the UI program for one question (screenshot send, MCP approval) and reads its one-line answer within a time limit.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{DataPaths, InstallLayout};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use zeroize::Zeroizing;

use crate::util::AgentLog;

const POLL: Duration = Duration::from_millis(100);
const START_GRACE: Duration = Duration::from_secs(5);
const EXIT_WAIT: Duration = Duration::from_secs(2);
const MAX_ANSWER: usize = 2048;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PromptOutcome {
    Unavailable,
    Ended(Option<ExitStatus>),
    Answer(Zeroizing<String>),
    Cancelled,
    TimedOut,
}

pub(crate) fn run_ui_prompt(
    install_dir: &Path,
    flag: &str,
    payload: Zeroizing<String>,
    shown_for: Duration,
    cancelled: &dyn Fn() -> bool,
) -> PromptOutcome {
    let exe = InstallLayout::full(install_dir, InstallLayout::UI_EXE);
    if !exe.is_file()
        || !br_core::install_integrity::verify_install_file(install_dir, InstallLayout::UI_EXE)
    {
        AgentLog::warn(&format!(
            "{flag}: the UI exe is missing or does not match the install manifest"
        ));
        return PromptOutcome::Unavailable;
    }
    let mut cmd = Command::new(&exe);
    cmd.arg(flag)
        .current_dir(DataPaths::ensure_run_dir(&DataPaths::home()));
    ask(cmd, payload, shown_for + START_GRACE, cancelled)
}

fn ask(
    mut cmd: Command,
    payload: Zeroizing<String>,
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
) -> PromptOutcome {
    let started = Instant::now();
    let spawned = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            AgentLog::warn_err("UI prompt start", &e.to_string());
            return PromptOutcome::Unavailable;
        }
    };
    // SAFETY: AllowSetForegroundWindow takes only a PID value with no pointer preconditions.
    unsafe {
        let _ = AllowSetForegroundWindow(child.id());
    }
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        finish(&mut child, Duration::ZERO);
        return PromptOutcome::Unavailable;
    };
    let (tx, rx) = mpsc::channel::<Zeroizing<String>>();
    let talker = thread::Builder::new()
        .name("BetterRecall.UiPrompt".to_string())
        .spawn(move || {
            if stdin.write_all(payload.as_bytes()).is_err() {
                return;
            }
            drop(stdin);
            drop(payload);
            if let Some(line) = read_answer(stdout) {
                let _ = tx.send(line);
            }
        });
    if talker.is_err() {
        finish(&mut child, Duration::ZERO);
        return PromptOutcome::Unavailable;
    }
    loop {
        if cancelled() {
            finish(&mut child, Duration::ZERO);
            return PromptOutcome::Cancelled;
        }
        match rx.recv_timeout(POLL) {
            Ok(line) => {
                finish(&mut child, EXIT_WAIT);
                // PRIVACY: a cancel or lock that came with the answer wins over the answer.
                return if cancelled() {
                    PromptOutcome::Cancelled
                } else {
                    PromptOutcome::Answer(line)
                };
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if started.elapsed() >= limit {
                    finish(&mut child, Duration::ZERO);
                    return PromptOutcome::TimedOut;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return PromptOutcome::Ended(finish(&mut child, EXIT_WAIT));
            }
        }
    }
}

// PRIVACY: the answer can hold the unlock password, so every buffer it passes through is wiped.
fn read_answer(mut from: impl Read) -> Option<Zeroizing<String>> {
    let mut buf = Zeroizing::new(vec![0u8; MAX_ANSWER]);
    let mut len = 0;
    while len < buf.len() && !buf[..len].contains(&b'\n') {
        match from.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(_) => return None,
        }
    }
    let end = buf[..len].iter().position(|b| *b == b'\n').map_or(len, |i| i + 1);
    let line = std::str::from_utf8(&buf[..end]).ok()?;
    (!line.is_empty()).then(|| Zeroizing::new(line.to_string()))
}

fn finish(child: &mut Child, grace: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + grace;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return child.wait().ok();
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn powershell(script: &str) -> Command {
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
        cmd
    }

    fn payload(len: usize) -> Zeroizing<String> {
        Zeroizing::new("x".repeat(len))
    }

    #[test]
    fn a_prompt_that_never_reads_or_never_exits_is_ended_a17() {
        let _why = br_testwhy::why!("0.8.0 A17: writing the question to a prompt program that does not read blocked before the time limit started, and a program that answered but stayed open was waited for without limit; the write runs on its own thread after the clock starts and the last wait is bounded");
        let t = Instant::now();
        let deaf = ask(
            powershell("Start-Sleep 60"),
            payload(1 << 20),
            Duration::from_secs(2),
            &|| false,
        );
        assert_eq!(deaf, PromptOutcome::TimedOut);
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());

        let t = Instant::now();
        let stays = ask(
            powershell("$null = [Console]::In.ReadToEnd(); [Console]::Out.WriteLine('send'); [Console]::Out.Flush(); Start-Sleep 60"),
            payload(1 << 20),
            Duration::from_secs(40),
            &|| false,
        );
        assert_eq!(stays, PromptOutcome::Answer(Zeroizing::new("send\r\n".to_string())));
        assert!(t.elapsed() < Duration::from_secs(45), "{:?}", t.elapsed());

        let gone = ask(powershell("exit 3"), payload(1 << 20), Duration::from_secs(40), &|| false);
        assert!(matches!(gone, PromptOutcome::Ended(Some(s)) if s.code() == Some(3)), "{gone:?}");
        let cancelled = ask(powershell("Start-Sleep 60"), payload(16), Duration::from_secs(40), &|| true);
        assert_eq!(cancelled, PromptOutcome::Cancelled);
    }
}
