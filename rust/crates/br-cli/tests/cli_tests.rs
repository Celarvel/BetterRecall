// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use br_cli::{CliConnection, CliEnv, ERR_NOT_TRUSTED, USAGE, run_cli, run_mcp_cli};
use br_contracts::LineError;
use br_core::{AgentPresence, CliPurge, PipeConnectResult};
use br_mcp_clients::{ClientEnv, McpTarget};

struct FakeConn {
    sent: Arc<Mutex<Vec<String>>>,
    replies: VecDeque<Result<Option<String>, LineError>>,
    stream_lines: VecDeque<Result<Option<String>, LineError>>,
}

impl FakeConn {
    fn with_replies(replies: Vec<&str>) -> Self {
        Self::with_replies_and_sent(replies, Arc::new(Mutex::new(Vec::new())))
    }

    fn with_replies_and_sent(replies: Vec<&str>, sent: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            sent,
            replies: replies.into_iter().map(|s| Ok(Some(s.to_string()))).collect(),
            stream_lines: VecDeque::new(),
        }
    }
}

impl CliConnection for FakeConn {
    fn request(&mut self, line: &str) -> Result<Option<String>, LineError> {
        self.sent.lock().unwrap().push(line.to_string());
        self.replies.pop_front().unwrap_or(Ok(None))
    }

    fn read_line(&mut self) -> Result<Option<String>, LineError> {
        self.stream_lines.pop_front().unwrap_or(Ok(None))
    }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_string()).collect()
}

#[test]
fn the_guide_needs_no_agent_u7() {
    let _why = br_testwhy::why!("verified behavior: betterrecall wiki writes pages to stdout with exit 0; an unknown page, section or search and a wrong option go to stderr with exit 1 (0.8.0 U7)");
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = br_cli::wiki::run_wiki_cli(&args, 80, &mut out, &mut err);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    };
    for args in [&[][..], &["shortcuts"], &["Keyboard", "shortcuts"], &["shortcuts", "panic", "key"], &["--search", "panic", "key"]] {
        let (code, out, err) = run(args);
        assert!(code == 0 && out.starts_with("===== ") && out.is_ascii() && err.is_empty(), "{args:?}: {err}");
    }
    for args in [&["shorcuts"][..], &["shortcuts", "qqq"], &["--search"], &["--search", "qqzz"], &["--what"]] {
        let (code, out, err) = run(args);
        assert!(code == 1 && out.is_empty() && !err.is_empty(), "{args:?}: {out}");
    }
}

#[test]
fn usage_on_missing_or_wrong_verb() {
    let _why = br_testwhy::why!("documented: bad CLI args print usage to stderr and exit 1 without connecting (agents.md 2.4, 3.7)");
    for args in [s(&[]), s(&["ipc"]), s(&["status", "now"])] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_cli(
            &args,
            CliEnv {
                connect: || -> (PipeConnectResult, Option<FakeConn>) {
                    panic!("should not connect on bad usage")
                },
                not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
                interactive: false,
                read_answer: || None,
                stdout: &mut out,
                stderr: &mut err,
                wait: &|| panic!("nothing to wait for"),
                _marker: PhantomData,
            },
        );
        assert_eq!(code, 1);
        assert!(out.is_empty());
        assert_eq!(String::from_utf8(err).unwrap().trim(), USAGE);
    }
}

#[test]
fn not_running_and_ipc_off_exit_codes() {
    let _why = br_testwhy::why!("documented: CLI exits 2 if not running or untrusted (PRIVACY lib.rs:162) and 3 if IPC off (agents.md 2.4)");
    for (trusted, not_answering_msg, not_answering_exit, expected_msg, expected_exit) in [
        (
            true,
            AgentPresence::ERR_NOT_RUNNING,
            2,
            AgentPresence::ERR_NOT_RUNNING,
            2,
        ),
        (
            true,
            AgentPresence::ERR_IPC_OFF,
            3,
            AgentPresence::ERR_IPC_OFF,
            3,
        ),
        (
            false,
            AgentPresence::ERR_NOT_RUNNING,
            2,
            ERR_NOT_TRUSTED,
            2,
        ),
    ] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_cli(
            &s(&["ipc", "ping"]),
            CliEnv {
                connect: || -> (PipeConnectResult, Option<FakeConn>) {
                    let res = if trusted {
                        PipeConnectResult::NotRunning
                    } else {
                        PipeConnectResult::NotTrusted
                    };
                    (res, None)
                },
                not_answering: || (not_answering_msg, not_answering_exit),
                interactive: false,
                read_answer: || None,
                stdout: &mut out,
                stderr: &mut err,
                wait: &|| panic!("nothing to wait for"),
                _marker: PhantomData,
            },
        );
        assert_eq!(code, expected_exit);
        assert_eq!(String::from_utf8(out).unwrap().trim(), expected_msg);
        assert!(err.is_empty());
    }
}

#[test]
fn ok_and_error_envelopes_map_to_exit_0_and_1() {
    let _why = br_testwhy::why!("documented: CLI ipc exits 0 on ok:true and 1 on ok:false envelopes (agents.md 2.4)");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["IPC", "ping"]),
        CliEnv {
            connect: || {
                (
                    PipeConnectResult::Ok,
                    Some(FakeConn::with_replies(vec![r#"{"ok":true,"data":{"pong":true}}"#])),
                )
            },
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || None,
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(code, 0);
    assert_eq!(
        String::from_utf8(out).unwrap().trim(),
        r#"{"ok":true,"data":{"pong":true}}"#
    );
    assert!(err.is_empty());

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["ipc", "get", "missing"]),
        CliEnv {
            connect: || {
                (
                    PipeConnectResult::Ok,
                    Some(FakeConn::with_replies(vec![r#"{"ok":false,"error":"Not found."}"#])),
                )
            },
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || None,
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(out).unwrap().trim(),
        r#"{"ok":false,"error":"Not found."}"#
    );
    assert!(err.is_empty());
}

#[test]
fn failed_purge_confirm_prints_hint_to_stderr() {
    let _why = br_testwhy::why!("aea96af: CLI purge confirm failed without session token; lone purge confirm prints usage hint to stderr (agents.md 2.4)");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["ipc", "purge", "confirm", "badtoken"]),
        CliEnv {
            connect: || {
                (
                    PipeConnectResult::Ok,
                    Some(FakeConn::with_replies(vec![r#"{"ok":false,"error":"Invalid token."}"#])),
                )
            },
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || None,
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(code, 1);
    assert_eq!(String::from_utf8(err).unwrap().trim(), CliPurge::HINT_CONFIRM);
}

#[test]
fn io_error_or_invalid_json_returns_1() {
    let _why = br_testwhy::why!("documented: CLI ipc exits 1 when the pipe returns no response or invalid JSON (agents.md 2.4)");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["ipc", "ping"]),
        CliEnv {
            connect: || {
                let mut conn = FakeConn::with_replies(vec![]);
                conn.replies
                    .push_back(Err(LineError::Io(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))));
                (PipeConnectResult::Ok, Some(conn))
            },
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || None,
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(code, 1);

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["ipc", "ping"]),
        CliEnv {
            connect: || (PipeConnectResult::Ok, Some(FakeConn::with_replies(vec!["not-json"]))),
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || None,
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(code, 1);
    assert_eq!(String::from_utf8(out).unwrap().trim(), "not-json");
}

#[test]
fn subscribe_streams_until_eof() {
    let _why = br_testwhy::why!("documented: CLI ipc subscribe streams lines until pipe close (agents.md 2.4, 3.7)");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["ipc", "subscribe", "captures"]),
        CliEnv {
            connect: || {
                let mut conn = FakeConn::with_replies(vec![r#"{"ok":true,"data":{"subscribed":"captures"}}"#]);
                conn.stream_lines
                    .push_back(Ok(Some(r#"{"event":"capture","id":"s_1"}"#.to_string())));
                conn.stream_lines
                    .push_back(Ok(Some(r#"{"event":"capture","id":"s_2"}"#.to_string())));
                conn.stream_lines.push_back(Ok(None));
                (PipeConnectResult::Ok, Some(conn))
            },
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || None,
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(code, 0);
    let lines: Vec<String> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[1].contains("s_1"));
    assert!(lines[2].contains("s_2"));
}

#[test]
fn purge_with_yes_and_interactive_prompt_flow() {
    let _why = br_testwhy::why!("aea96af: CLI purge never confirmed across separate pipes; CliPurge previews and confirms on one connection with --yes or prompt");
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sent_c = Arc::clone(&sent);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["ipc", "purge", "app", "chrome.exe", "--yes"]),
        CliEnv {
            connect: || {
                (
                    PipeConnectResult::Ok,
                    Some(FakeConn::with_replies_and_sent(
                        vec![
                            r#"{"ok":true,"data":{"confirm":"tok123","rows":2}}"#,
                            r#"{"ok":true,"data":{"purged":2}}"#,
                        ],
                        Arc::clone(&sent_c),
                    )),
                )
            },
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || None,
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(code, 0);
    assert!(String::from_utf8(out).unwrap().contains(r#""purged":2"#));
    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            "purge app chrome.exe".to_string(),
            "purge confirm tok123".to_string()
        ]
    );

    let sent = Arc::new(Mutex::new(Vec::new()));
    let sent_c = Arc::clone(&sent);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["ipc", "purge", "app", "chrome.exe"]),
        CliEnv {
            connect: || {
                (
                    PipeConnectResult::Ok,
                    Some(FakeConn::with_replies_and_sent(
                        vec![r#"{"ok":true,"data":{"confirm":"tok123","rows":1}}"#],
                        Arc::clone(&sent_c),
                    )),
                )
            },
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: true,
            read_answer: || Some("no\n".to_string()),
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(code, 1);
    let err_text = String::from_utf8(err).unwrap();
    assert!(err_text.contains("Delete 1 capture?"));
    assert!(err_text.contains("Cancelled."));
    assert_eq!(*sent.lock().unwrap(), vec!["purge app chrome.exe".to_string()]);

    let sent = Arc::new(Mutex::new(Vec::new()));
    let sent_c = Arc::clone(&sent);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_cli(
        &s(&["ipc", "purge", "app", "chrome.exe"]),
        CliEnv {
            connect: || {
                (
                    PipeConnectResult::Ok,
                    Some(FakeConn::with_replies_and_sent(
                        vec![r#"{"ok":true,"data":{"confirm":"tok123","rows":1}}"#],
                        Arc::clone(&sent_c),
                    )),
                )
            },
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || Some("yes".to_string()),
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(code, 1);
    assert!(String::from_utf8(err).unwrap().contains(CliPurge::HINT_YES));
    assert_eq!(*sent.lock().unwrap(), vec!["purge app chrome.exe".to_string()]);
}

fn test_tmp_root() -> PathBuf {
    if let Some(t) = std::env::var_os("BR_TEST_TMP")
        && !t.is_empty()
    {
        return PathBuf::from(t);
    }
    if let Some(t) = std::env::var_os("CARGO_TARGET_DIR")
        && !t.is_empty()
    {
        return PathBuf::from(t).join("test-tmp");
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().and_then(|d| d.parent()).map(|d| d.join("test-tmp")))
        .expect("unable to determine cargo target dir for test temp folder")
}

#[test]
fn mcp_clients_add_remove_snippet_and_unknown_id() {
    let _why = br_testwhy::why!("8d46ade (D3, D5): mcp add wrote entries for unusable relays and always printed backup note; verify relay check, backup notes, and CLI exit codes");
    let base = test_tmp_root();
    fs::create_dir_all(&base).expect("create BR_TEST_TMP root");
    let tmp = tempfile::Builder::new()
        .prefix("br-cli-mcp-")
        .tempdir_in(&base)
        .expect("create tempdir");

    let client_env = ClientEnv {
        home: tmp.path().join("home"),
        appdata: tmp.path().join("appdata"),
        xdg_config_home: None,
        codex_home: None,
        local_appdata: None,
    };
    fs::create_dir_all(client_env.home.join(".cursor")).unwrap();
    let relay = tmp.path().join("app").join("bin").join("betterrecall-mcp.exe");

    let target = McpTarget::new(tmp.path(), relay.clone(), true);
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        run_mcp_cli(&s(&["clients"]), &client_env, &target, &mut out, &mut err),
        0
    );
    assert!(
        String::from_utf8(err)
            .unwrap()
            .starts_with("warning: BetterRecall's MCP relay is not at")
    );
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        run_mcp_cli(
            &s(&["add", "cursor"]),
            &client_env,
            &target,
            &mut out,
            &mut err
        ),
        1
    );
    assert!(out.is_empty());
    assert!(
        String::from_utf8(err)
            .unwrap()
            .contains("MCP relay is not at")
    );
    assert!(!client_env.home.join(".cursor").join("mcp.json").exists());

    fs::create_dir_all(relay.parent().unwrap()).unwrap();
    fs::write(&relay, b"relay").unwrap();
    let custom = McpTarget::new(tmp.path(), relay.clone(), false);
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        run_mcp_cli(
            &s(&["add", "cursor"]),
            &client_env,
            &custom,
            &mut out,
            &mut err
        ),
        1
    );
    assert!(
        String::from_utf8(err)
            .unwrap()
            .contains("no install record")
    );

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_mcp_cli(&s(&["clients"]), &client_env, &target, &mut out, &mut err);
    assert_eq!(code, 0);
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    let listing = String::from_utf8(out).unwrap();
    assert!(listing.contains("cursor\tCursor\tdetected=yes\tstate=absent"));
    assert!(listing.contains("claude-code\tClaude Code\tdetected=no\tstate=snippet\tsnippet"));

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_mcp_cli(
        &s(&["add", "cursor"]),
        &client_env,
        &target,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    assert!(err.is_empty());
    assert!(String::from_utf8(out).unwrap().contains("cursor: added"));
    assert!(client_env.home.join(".cursor").join("mcp.json").is_file());

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_mcp_cli(
        &s(&["snippet", "claude-code"]),
        &client_env,
        &target,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    assert!(err.is_empty());
    let snip_out = String::from_utf8(out).unwrap();
    assert!(snip_out.contains("Command: claude mcp add --scope user betterrecall --"));
    assert!(snip_out.contains(&relay.to_string_lossy().into_owned()));

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_mcp_cli(
        &s(&["remove", "cursor"]),
        &client_env,
        &target,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    assert!(err.is_empty());
    let removed_line = String::from_utf8(out).unwrap();
    assert!(removed_line.contains("cursor: removed"));
    assert!(removed_line.contains("(backup: "), "{removed_line}");

    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        run_mcp_cli(
            &s(&["add", "cursor"]),
            &client_env,
            &target,
            &mut out,
            &mut err
        ),
        0
    );
    let readd_line = String::from_utf8(out).unwrap();
    assert!(
        readd_line.contains("(backup from the first edit kept: "),
        "{readd_line}"
    );
    assert!(!readd_line.contains("(backup: "), "{readd_line}");

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_mcp_cli(
        &s(&["add", "does-not-exist"]),
        &client_env,
        &target,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert!(String::from_utf8(err).unwrap().contains("unknown MCP client"));

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_mcp_cli(&s(&[]), &client_env, &target, &mut out, &mut err);
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert_eq!(String::from_utf8(err).unwrap().trim(), USAGE);
}

fn run_gate(words: &[&str], stream: &[&str]) -> (String, String) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sent_c = Arc::clone(&sent);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut args = s(&["ipc"]);
    args.extend(s(words));
    let code = run_cli(
        &args,
        CliEnv {
            connect: || {
                let mut conn = FakeConn::with_replies_and_sent(vec![r#"{"ok":true,"data":{}}"#], sent_c);
                conn.stream_lines.extend(stream.iter().map(|l| Ok(Some((*l).to_string()))));
                (PipeConnectResult::Ok, Some(conn))
            },
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || None,
            stdout: &mut out,
            stderr: &mut err,
            wait: &|| panic!("nothing to wait for"),
            _marker: PhantomData,
        },
    );
    assert_eq!(0, code);
    let line = sent.lock().unwrap()[0].clone();
    (line, String::from_utf8(out).unwrap())
}

#[test]
fn gate_subscribe_streams_events() {
    let _why = br_testwhy::why!("s20 E3: 'betterrecall ipc gate subscribe' printed the acknowledgement and exited, because only lines starting with 'subscribe' were read as a stream");
    for words in [&["gate", "subscribe"][..], &["Gate  subscribe"][..]] {
        let (_, out) = run_gate(words, &[r#"{"event":"started"}"#, r#"{"event":"finished"}"#]);
        assert_eq!(3, out.lines().count(), "{out}");
    }
    let (_, out) = run_gate(&["gate", "status"], &["never read"]);
    assert_eq!(1, out.lines().count(), "{out}");
}

#[test]
fn a_quoted_rule_name_stays_one_name() {
    let _why = br_testwhy::why!("s20 B14: the shell strips the quotes of gate run \"Lamp 1\", so the pipe read rule 'Lamp' with the payload '1'; the CLI sends a name with spaces as a JSON string");
    for (words, want) in [
        (&["gate", "run", "Lamp 1", "{\"a\":1}"][..], r#"gate run "Lamp 1" {"a":1}"#),
        (&["gate", "run", "Lamp {\"a\": 1}"][..], r#"gate run Lamp {"a": 1}"#),
        (&["gate", "run", "Lamp"][..], "gate run Lamp"),
        (&["gate", "run", "Lamp", "1"][..], "gate run Lamp 1"),
        (&["gate", "history", "Lamp 1"][..], "gate history Lamp 1"),
    ] {
        assert_eq!(want, run_gate(words, &[]).0);
    }
}

#[test]
fn a_lost_connection_is_said_s21_e16() {
    let _why = br_testwhy::why!("s21 E16: when BetterRecall restarted during a command the CLI ended with exit code 1 and no text, so nobody could tell whether a purge ran");
    let preview = "{\"ok\":true,\"data\":{\"confirm\":\"t\",\"rows\":1}}";
    for (args, replies, said) in [
        (vec!["ipc", "status"], vec![], "not known whether"),
        (vec!["ipc", "purge", "last", "60", "--yes"], vec![], "Nothing was deleted"),
        (vec!["ipc", "purge", "last", "60", "--yes"], vec![preview], "not known whether"),
    ] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_cli(
            &s(&args),
            CliEnv {
                connect: || (PipeConnectResult::Ok, Some(FakeConn::with_replies(replies))),
                not_answering: || ("", 3),
                interactive: false,
                read_answer: || None,
                stdout: &mut out,
                stderr: &mut err,
                wait: &|| panic!("nothing to wait for"),
                _marker: PhantomData,
            },
        );
        assert_eq!(1, code);
        let err = String::from_utf8(err).unwrap();
        assert!(err.contains(said), "{args:?}: {err}");
    }
}

const PENDING: &str = r#"{"ok":false,"error":"approval_pending","message":"m"}"#;

fn waited(args: &[&str], replies: Vec<&str>, wait: &dyn Fn() -> bool) -> (i32, String, String, usize) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let conn = FakeConn::with_replies_and_sent(replies, sent.clone());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_cli(
        &s(args),
        CliEnv {
            connect: || (PipeConnectResult::Ok, Some(conn)),
            not_answering: || (AgentPresence::ERR_NOT_RUNNING, 2),
            interactive: false,
            read_answer: || None,
            wait,
            stdout: &mut out,
            stderr: &mut err,
            _marker: PhantomData,
        },
    );
    let n = sent.lock().unwrap().len();
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap(), n)
}

#[test]
fn waits_for_the_answer_to_the_read_question() {
    let _why = br_testwhy::why!("0.8.0 D-26: the agent answers approval_pending at once, so a script that reads the history failed before the user could answer; the command line says so, asks again every second and gives up after 60");
    let ok = r#"{"ok":true,"data":[]}"#;
    let (code, out, err, n) = waited(&["ipc", "latest"], vec![PENDING, PENDING, ok], &|| true);
    assert_eq!((0, ok, 3), (code, out.trim(), n));
    assert_eq!(1, err.matches("Waiting up to 60 seconds").count(), "{err}");

    let denied = r#"{"ok":false,"error":"approval_denied","message":"m"}"#;
    let (code, out, _, n) = waited(&["ipc", "latest"], vec![PENDING, denied], &|| true);
    assert_eq!((1, denied, 2), (code, out.trim(), n));

    let (code, out, _, n) = waited(&["ipc", "latest"], vec![PENDING; 100], &|| true);
    assert_eq!((1, PENDING, 1 + br_cli::WAIT_TRIES), (code, out.trim(), n));
    let (code, _, _, n) = waited(&["ipc", "latest"], vec![PENDING; 100], &|| false);
    assert_eq!((1, 1), (code, n), "Ctrl+C");

    let preview = r#"{"ok":true,"data":{"rows":2,"confirm":"T"}}"#;
    let done = r#"{"ok":true,"data":{"deleted":2}}"#;
    let (code, out, _, n) =
        waited(&["ipc", "purge", "last", "1h", "--yes"], vec![PENDING, preview, done], &|| true);
    assert_eq!((0, 3), (code, n), "{out}");
    assert_eq!(1, out.matches("confirm").count(), "{out}");
}
