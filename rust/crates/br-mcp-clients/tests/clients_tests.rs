// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Integration tests for `br-mcp-clients`.

use std::fs;
use std::path::{Path, PathBuf};

use br_mcp_clients::{
    ChangeKind, ClientEnv, ClientError, ClientKind, EntryState, McpTarget, add, add_for, list,
    remove, snippet,
};
use tempfile::TempDir;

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

fn new_test_dir(prefix: &str) -> TempDir {
    let base = test_tmp_root();
    fs::create_dir_all(&base).expect("create BR_TEST_TMP root");
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(&base)
        .expect("create test tempdir")
}

fn env_in(root: &Path) -> ClientEnv {
    ClientEnv {
        home: root.join("home"),
        appdata: root.join("appdata"),
        xdg_config_home: None,
        codex_home: None,
        local_appdata: None,
    }
}

fn sample_relay() -> PathBuf {
    PathBuf::from(r"K:\Fake Program Files\Better Recall\app\bin\betterrecall-mcp.exe")
}

fn assert_no_temp_files(dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    for entry in fs::read_dir(dir).expect("read_dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.ends_with(".tmp"),
            "leftover temp file found: {}",
            entry.path().display()
        );
    }
}

const ALL_WRITABLE: &[&str] = &[
    "claude-desktop",
    "antigravity",
    "gemini-cli",
    "cursor",
    "windsurf",
    "vscode",
    "muse-code",
    "codex",
];

fn detect_dir_for(env: &ClientEnv, id: &str) -> PathBuf {
    match id {
        "claude-desktop" => env.appdata.join("Claude"),
        "antigravity" => env.home.join(".gemini").join("antigravity-cli"),
        "gemini-cli" => env.home.join(".gemini"),
        "cursor" => env.home.join(".cursor"),
        "windsurf" => env.home.join(".codeium").join("windsurf"),
        "vscode" => env.appdata.join("Code").join("User"),
        "muse-code" => env
            .xdg_config_home
            .clone()
            .unwrap_or_else(|| env.home.join(".config"))
            .join("muse"),
        "codex" => env
            .codex_home
            .clone()
            .unwrap_or_else(|| env.home.join(".codex")),
        other => panic!("unexpected writable client {other}"),
    }
}

#[test]
fn all_writable_clients_missing_file_lifecycle() {
    let _why = br_testwhy::why!("documented: 8 writable MCP clients refuse undetected dirs, write only the betterrecall entry atomically, and leave empty servers keys on remove (agents.md 3.7)");
    let relay = sample_relay();
    let relay_str = relay.to_string_lossy().into_owned();

    for &id in ALL_WRITABLE {
        let tmp = new_test_dir("br-mcp-life-");
        let env = env_in(tmp.path());

        let err = add(&env, id, &relay, None).unwrap_err();
        assert!(
            matches!(err, ClientError::NotDetected(_)),
            "{id}: expected NotDetected, got {err:?}"
        );

        let rem = remove(&env, id).expect("remove on missing file");
        assert_eq!(rem.kind, ChangeKind::NotPresent, "{id}");
        assert!(rem.backup.is_none(), "{id}");
        assert!(!rem.path.exists(), "{id}");

        fs::create_dir_all(detect_dir_for(&env, id)).expect("create detect dir");

        let added = add(&env, id, &relay, None).expect("add into missing file");
        assert_eq!(added.kind, ChangeKind::Added, "{id}");
        assert!(added.backup.is_none(), "{id}");
        assert!(added.path.is_file(), "{id}");
        assert_no_temp_files(added.path.parent().expect("parent"));

        let statuses = list(&env, &relay, None);
        let st = statuses.iter().find(|s| s.id == id).expect("client in list");
        assert!(st.detected, "{id}");
        assert_eq!(
            st.state,
            EntryState::Present {
                command: Some(relay_str.clone()),
                matches: true
            },
            "{id}"
        );

        let again = add(&env, id, &relay, None).expect("second add");
        assert_eq!(again.kind, ChangeKind::Unchanged, "{id}");
        assert!(again.backup.is_none(), "{id}");

        let removed = remove(&env, id).expect("remove");
        assert_eq!(removed.kind, ChangeKind::Removed, "{id}");
        assert!(removed.backup.as_ref().is_some_and(|b| b.is_file()), "{id}");
        assert!(removed.path.is_file(), "{id}");

        let statuses_after = list(&env, &relay, None);
        let st_after = statuses_after
            .iter()
            .find(|s| s.id == id)
            .expect("client in list");
        assert_eq!(st_after.state, EntryState::Absent, "{id}");

        let content_after = fs::read_to_string(&removed.path).expect("read after remove");
        let expected_key = match id {
            "vscode" => "\"servers\"",
            "muse-code" => "\"mcp_servers\"",
            "codex" => "[mcp_servers]",
            _ => "\"mcpServers\"",
        };
        assert!(
            content_after.contains(expected_key),
            "{id}: expected empty servers key {expected_key} to remain in:\n{content_after}"
        );

        let rem2 = remove(&env, id).expect("second remove");
        assert_eq!(rem2.kind, ChangeKind::NotPresent, "{id}");
        assert!(rem2.backup.is_none(), "{id}");
    }
}

#[test]
fn json_preserves_other_servers_unknown_keys_and_order() {
    let _why = br_testwhy::why!("9a3a1ea: jsonc-parser CST escaped only quotes, breaking Windows paths; JSON edits must stay valid and preserve other servers, unknown keys, and order");
    let tmp = new_test_dir("br-mcp-json-");
    let env = env_in(tmp.path());
    let relay = sample_relay();

    let dir = env.home.join(".cursor");
    fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("mcp.json");
    let original = concat!(
        "{\n",
        "  \"theme\": \"dark\",\n",
        "  \"mcpServers\": {\n",
        "    \"alpha\": {\n",
        "      \"command\": \"C:\\\\tools\\\\alpha.exe\",\n",
        "      \"args\": [\"--stdio\"]\n",
        "    }\n",
        "  },\n",
        "  \"trailingKey\": 42\n",
        "}\n"
    );
    fs::write(&cfg, original).unwrap();

    let res = add(&env, "cursor", &relay, None).expect("add cursor");
    assert_eq!(res.kind, ChangeKind::Added);
    let bak = res.backup.expect("backup created");
    assert_eq!(fs::read_to_string(&bak).unwrap(), original);

    let updated = fs::read_to_string(&cfg).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&updated).expect("valid json");
    assert_eq!(parsed["theme"], "dark");
    assert_eq!(parsed["trailingKey"], 42);
    assert_eq!(parsed["mcpServers"]["alpha"]["command"], r"C:\tools\alpha.exe");
    assert_eq!(parsed["mcpServers"]["alpha"]["args"][0], "--stdio");
    assert_eq!(
        parsed["mcpServers"]["betterrecall"]["command"],
        relay.to_string_lossy().as_ref()
    );
    assert_eq!(parsed["mcpServers"]["betterrecall"]["args"], serde_json::json!([]));

    let i_theme = updated.find("\"theme\"").unwrap();
    let i_servers = updated.find("\"mcpServers\"").unwrap();
    let i_trailing = updated.find("\"trailingKey\"").unwrap();
    assert!(i_theme < i_servers && i_servers < i_trailing);

    let rem = remove(&env, "cursor").expect("remove cursor");
    assert_eq!(rem.kind, ChangeKind::Removed);
    let after_rem = fs::read_to_string(&cfg).unwrap();
    let parsed_rem: serde_json::Value = serde_json::from_str(&after_rem).expect("valid json");
    assert_eq!(parsed_rem["theme"], "dark");
    assert_eq!(parsed_rem["trailingKey"], 42);
    assert_eq!(parsed_rem["mcpServers"]["alpha"]["command"], r"C:\tools\alpha.exe");
    assert!(parsed_rem["mcpServers"].get("betterrecall").is_none());
}

#[test]
fn vscode_jsonc_preserves_comments_and_other_servers() {
    let _why = br_testwhy::why!("documented: VS Code mcp.json uses JSONC under servers with type stdio and must keep comments and other servers across add and remove (agents.md 3.7)");
    let tmp = new_test_dir("br-mcp-vscode-");
    let env = env_in(tmp.path());
    let relay = sample_relay();

    let dir = env.appdata.join("Code").join("User");
    fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("mcp.json");
    let original = concat!(
        "// top-level comment\n",
        "{\n",
        "  /* block comment */\n",
        "  \"servers\": {\n",
        "    // existing server comment\n",
        "    \"other\": {\n",
        "      \"type\": \"stdio\",\n",
        "      \"command\": \"other-mcp\"\n",
        "    }\n",
        "  },\n",
        "  \"inputs\": []\n",
        "}\n"
    );
    fs::write(&cfg, original).unwrap();

    let res = add(&env, "vscode", &relay, None).expect("add vscode");
    assert_eq!(res.kind, ChangeKind::Added);
    let text = fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("// top-level comment"));
    assert!(text.contains("/* block comment */"));
    assert!(text.contains("// existing server comment"));
    assert!(text.contains("\"other\""));
    assert!(text.contains("\"type\": \"stdio\""));
    assert!(text.contains("\"inputs\": []"));

    let st = list(&env, &relay, None)
        .into_iter()
        .find(|s| s.id == "vscode")
        .unwrap();
    assert_eq!(
        st.state,
        EntryState::Present {
            command: Some(relay.to_string_lossy().into_owned()),
            matches: true,
        }
    );

    let rem = remove(&env, "vscode").expect("remove vscode");
    assert_eq!(rem.kind, ChangeKind::Removed);
    let after = fs::read_to_string(&cfg).unwrap();
    assert!(after.contains("// top-level comment"));
    assert!(after.contains("/* block comment */"));
    assert!(after.contains("// existing server comment"));
    assert!(after.contains("\"other\""));
    assert!(!after.contains("\"betterrecall\""));
}

#[test]
fn codex_toml_preserves_comments_unknown_keys_and_codex_home() {
    let _why = br_testwhy::why!("documented: Codex config.toml honours CODEX_HOME and [mcp_servers.betterrecall] while preserving comments and other keys (agents.md 3.7)");
    let tmp = new_test_dir("br-mcp-codex-");
    let mut env = env_in(tmp.path());
    let custom_codex = tmp.path().join("custom-codex");
    fs::create_dir_all(&custom_codex).unwrap();
    env.codex_home = Some(custom_codex.clone());

    let relay = sample_relay();
    let cfg = custom_codex.join("config.toml");
    let original = concat!(
        "# Codex config header\n",
        "model = \"o3\"\n",
        "\n",
        "[mcp_servers.existing]\n",
        "# keep this comment\n",
        "command = \"C:\\\\bin\\\\existing.exe\"\n",
        "args = [\"--flag\"]\n"
    );
    fs::write(&cfg, original).unwrap();

    let res = add(&env, "codex", &relay, None).expect("add codex");
    assert_eq!(res.kind, ChangeKind::Added);
    assert_eq!(res.path, cfg);
    assert_eq!(fs::read_to_string(res.backup.unwrap()).unwrap(), original);

    let text = fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("# Codex config header"));
    assert!(text.contains("model = \"o3\""));
    assert!(text.contains("# keep this comment"));
    assert!(text.contains("[mcp_servers.existing]"));
    assert!(text.contains("[mcp_servers.betterrecall]"));

    let st = list(&env, &relay, None)
        .into_iter()
        .find(|s| s.id == "codex")
        .unwrap();
    assert_eq!(
        st.state,
        EntryState::Present {
            command: Some(relay.to_string_lossy().into_owned()),
            matches: true,
        }
    );

    assert_eq!(
        add(&env, "codex", &relay, None).unwrap().kind,
        ChangeKind::Unchanged
    );

    let rem = remove(&env, "codex").expect("remove codex");
    assert_eq!(rem.kind, ChangeKind::Removed);
    let after = fs::read_to_string(&cfg).unwrap();
    assert!(after.contains("# Codex config header"));
    assert!(after.contains("model = \"o3\""));
    assert!(after.contains("# keep this comment"));
    assert!(after.contains("[mcp_servers.existing]"));
    assert!(!after.contains("betterrecall"));
}

#[test]
fn muse_code_schema_version_and_xdg_config_home() {
    let _why = br_testwhy::why!("documented: Muse Code config honours XDG_CONFIG_HOME, writes mcp_servers with transport stdio, and sets schema_version 1 only on new files (agents.md 3.7)");
    let tmp = new_test_dir("br-mcp-muse-");
    let mut env = env_in(tmp.path());
    let xdg = tmp.path().join("xdg");
    let muse_dir = xdg.join("muse");
    fs::create_dir_all(&muse_dir).unwrap();
    env.xdg_config_home = Some(xdg);

    let relay = sample_relay();

    let res = add(&env, "muse-code", &relay, None).expect("add muse-code");
    assert_eq!(res.kind, ChangeKind::Added);
    let created: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&res.path).unwrap()).unwrap();
    assert_eq!(created["schema_version"], 1);
    assert_eq!(created["mcp_servers"]["betterrecall"]["transport"], "stdio");
    assert_eq!(
        created["mcp_servers"]["betterrecall"]["command"],
        relay.to_string_lossy().as_ref()
    );
    assert_eq!(
        created["mcp_servers"]["betterrecall"]["args"],
        serde_json::json!([])
    );

    let existing = "{\n  \"schema_version\": 2,\n  \"other\": true\n}\n";
    fs::write(&res.path, existing).unwrap();
    let res2 = add(&env, "muse-code", &relay, None).expect("add into existing muse-code");
    assert_eq!(res2.kind, ChangeKind::Added);
    let updated: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&res.path).unwrap()).unwrap();
    assert_eq!(updated["schema_version"], 2);
    assert_eq!(updated["other"], true);
    assert_eq!(updated["mcp_servers"]["betterrecall"]["transport"], "stdio");
}

#[test]
fn bom_and_crlf_preserved_json_and_toml() {
    let _why = br_testwhy::why!("documented: MCP client config edits must preserve UTF-8 BOM and CRLF line endings in JSON and TOML files (agents.md 3.7)");
    let tmp = new_test_dir("br-mcp-bom-");
    let env = env_in(tmp.path());
    let relay = sample_relay();

    let cursor_dir = env.home.join(".cursor");
    fs::create_dir_all(&cursor_dir).unwrap();
    let cursor_cfg = cursor_dir.join("mcp.json");
    let mut json_bytes = b"\xEF\xBB\xBF".to_vec();
    json_bytes.extend_from_slice(b"{\r\n  \"mcpServers\": {}\r\n}\r\n");
    fs::write(&cursor_cfg, &json_bytes).unwrap();

    add(&env, "cursor", &relay, None).expect("add cursor bom+crlf");
    let out_json = fs::read(&cursor_cfg).unwrap();
    assert!(out_json.starts_with(b"\xEF\xBB\xBF"), "JSON BOM lost");
    let out_json_str = std::str::from_utf8(&out_json[3..]).unwrap();
    assert!(out_json_str.contains("\r\n"), "JSON CRLF lost");
    assert!(
        !out_json_str.replace("\r\n", "").contains('\n'),
        "JSON introduced bare LF"
    );

    let codex_dir = env.home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let codex_cfg = codex_dir.join("config.toml");
    let mut toml_bytes = b"\xEF\xBB\xBF".to_vec();
    toml_bytes.extend_from_slice(b"model = \"o3\"\r\n");
    fs::write(&codex_cfg, &toml_bytes).unwrap();

    add(&env, "codex", &relay, None).expect("add codex bom+crlf");
    let out_toml = fs::read(&codex_cfg).unwrap();
    assert!(out_toml.starts_with(b"\xEF\xBB\xBF"), "TOML BOM lost");
    let out_toml_str = std::str::from_utf8(&out_toml[3..]).unwrap();
    assert!(out_toml_str.contains("\r\n"), "TOML CRLF lost");
    assert!(
        !out_toml_str.replace("\r\n", "").contains('\n'),
        "TOML introduced bare LF"
    );
}

#[test]
fn malformed_files_return_malformed_untouched_no_backup_no_temp() {
    let _why = br_testwhy::why!("documented: malformed JSON or TOML client configs report unreadable and fail add/remove without writing, backing up, or leaving temp files (agents.md 3.7)");
    let tmp = new_test_dir("br-mcp-bad-");
    let env = env_in(tmp.path());
    let relay = sample_relay();

    let cursor_dir = env.home.join(".cursor");
    fs::create_dir_all(&cursor_dir).unwrap();
    let cursor_cfg = cursor_dir.join("mcp.json");
    let broken_json = "{ not valid json";
    fs::write(&cursor_cfg, broken_json).unwrap();

    let err = add(&env, "cursor", &relay, None).unwrap_err();
    assert!(matches!(err, ClientError::Malformed { .. }));
    assert_eq!(fs::read_to_string(&cursor_cfg).unwrap(), broken_json);
    assert!(!cursor_dir.join("mcp.json.bak-betterrecall").exists());
    assert_no_temp_files(&cursor_dir);

    let st = list(&env, &relay, None)
        .into_iter()
        .find(|s| s.id == "cursor")
        .unwrap();
    assert!(matches!(st.state, EntryState::Unreadable(_)));

    let bad_servers = r#"{"mcpServers": ["not", "an", "object"]}"#;
    fs::write(&cursor_cfg, bad_servers).unwrap();
    assert!(matches!(
        add(&env, "cursor", &relay, None),
        Err(ClientError::Malformed { .. })
    ));
    assert!(matches!(
        remove(&env, "cursor"),
        Err(ClientError::Malformed { .. })
    ));
    assert_eq!(fs::read_to_string(&cursor_cfg).unwrap(), bad_servers);
    assert!(!cursor_dir.join("mcp.json.bak-betterrecall").exists());
    assert_no_temp_files(&cursor_dir);

    let codex_dir = env.home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let codex_cfg = codex_dir.join("config.toml");
    let bad_toml = "mcp_servers = \"nope\"\n";
    fs::write(&codex_cfg, bad_toml).unwrap();
    assert!(matches!(
        add(&env, "codex", &relay, None),
        Err(ClientError::Malformed { .. })
    ));
    assert!(matches!(
        remove(&env, "codex"),
        Err(ClientError::Malformed { .. })
    ));
    assert_eq!(fs::read_to_string(&codex_cfg).unwrap(), bad_toml);
    assert!(!codex_dir.join("config.toml.bak-betterrecall").exists());
    assert_no_temp_files(&codex_dir);
}

#[test]
fn stale_entry_reports_matches_false_and_add_updates_it() {
    let _why = br_testwhy::why!("documented: an existing betterrecall entry pointing at an old relay reports matches false and add updates it with a backup (agents.md 3.7)");
    let tmp = new_test_dir("br-mcp-stale-");
    let env = env_in(tmp.path());
    let old_relay = PathBuf::from(r"C:\Old\betterrecall-mcp.exe");
    let new_relay = sample_relay();

    let dir = env.appdata.join("Claude");
    fs::create_dir_all(&dir).unwrap();
    add(&env, "claude-desktop", &old_relay, None).expect("add old");

    let st = list(&env, &new_relay, None)
        .into_iter()
        .find(|s| s.id == "claude-desktop")
        .unwrap();
    assert_eq!(
        st.state,
        EntryState::Present {
            command: Some(old_relay.to_string_lossy().into_owned()),
            matches: false,
        }
    );

    let upd = add(&env, "claude-desktop", &new_relay, None).expect("update");
    assert_eq!(upd.kind, ChangeKind::Updated);
    assert!(upd.backup.is_some());

    let st2 = list(&env, &new_relay, None)
        .into_iter()
        .find(|s| s.id == "claude-desktop")
        .unwrap();
    assert_eq!(
        st2.state,
        EntryState::Present {
            command: Some(new_relay.to_string_lossy().into_owned()),
            matches: true,
        }
    );
}

#[test]
fn snippet_clients_detection_errors_and_content() {
    let _why = br_testwhy::why!("documented: 5 snippet-only MCP clients refuse add/remove and return client-specific command or config text for the relay path (agents.md 3.7)");
    let tmp = new_test_dir("br-mcp-snip-");
    let env = env_in(tmp.path());
    let relay = sample_relay();
    let relay_str = relay.to_string_lossy().into_owned();

    for st in list(&env, &relay, None) {
        assert!(!st.detected, "{} should not be detected", st.id);
        if matches!(st.kind, ClientKind::Snippet) {
            assert_eq!(st.state, EntryState::Unknown);
        }
    }

    fs::create_dir_all(&env.home).unwrap();
    fs::write(env.home.join(".claude.json"), "{}").unwrap();
    fs::create_dir_all(env.home.join(".dsh")).unwrap();

    let statuses = list(&env, &relay, None);
    assert!(statuses.iter().find(|s| s.id == "claude-code").unwrap().detected);
    assert!(statuses.iter().find(|s| s.id == "deepseek-harness").unwrap().detected);
    assert!(!statuses.iter().find(|s| s.id == "zed").unwrap().detected);
    assert!(!statuses.iter().find(|s| s.id == "cline").unwrap().detected);
    assert!(!statuses.iter().find(|s| s.id == "other").unwrap().detected);

    for id in ["claude-code", "deepseek-harness", "zed", "cline", "other"] {
        assert!(matches!(
            add(&env, id, &relay, None),
            Err(ClientError::SnippetOnly(_))
        ));
        assert!(matches!(remove(&env, id), Err(ClientError::SnippetOnly(_))));
    }

    assert!(matches!(
        add(&env, "nonexistent", &relay, None),
        Err(ClientError::UnknownClient(_))
    ));
    assert!(matches!(
        remove(&env, "nonexistent"),
        Err(ClientError::UnknownClient(_))
    ));
    assert!(matches!(
        snippet(&env, "nonexistent", &relay, None),
        Err(ClientError::UnknownClient(_))
    ));

    let cc = snippet(&env, "claude-code", &relay, None).unwrap();
    let cmd = cc.command.expect("claude-code has command");
    assert_eq!(
        cmd,
        format!("claude mcp add --scope user betterrecall -- \"{relay_str}\"")
    );
    assert!(cc.text.contains(&relay_str));

    let dsh = snippet(&env, "deepseek-harness", &relay, None).unwrap();
    assert!(dsh.command.is_none());
    assert!(dsh.text.contains("- insert:"));
    assert!(dsh.text.contains("@deepseek-ai/dsh-mcp-client"));
    assert!(dsh.text.contains("serverName: betterrecall"));
    assert!(dsh.text.contains("transport: stdio"));
    assert!(dsh.text.contains(&relay_str));
    assert!(dsh.text.to_lowercase().contains("merge"));
    assert!(dsh.target_hint.contains("cordis.patch.yml"));

    let zed = snippet(&env, "zed", &relay, None).unwrap();
    assert!(zed.text.contains("\"context_servers\""));
    assert!(zed.text.contains("\"betterrecall\""));
    assert!(zed.text.contains(&relay_str.replace('\\', "\\\\")));

    let cline = snippet(&env, "cline", &relay, None).unwrap();
    let cline_json: serde_json::Value = serde_json::from_str(&cline.text).expect("valid json");
    assert_eq!(cline_json["mcpServers"]["betterrecall"]["command"], relay_str);

    let other = snippet(&env, "other", &relay, None).unwrap();
    let other_json: serde_json::Value = serde_json::from_str(&other.text).expect("valid json");
    assert_eq!(other_json["mcpServers"]["betterrecall"]["command"], relay_str);
}

#[test]
fn add_preserves_user_keys_in_json_jsonc_and_toml() {
    let _why = br_testwhy::why!("3228960: mcp add rewrote the whole betterrecall entry and dropped user keys and TOML comments; updates must edit command and args in place");
    let tmp = new_test_dir("br-mcp-userkeys-");
    let env = env_in(tmp.path());
    let old_relay = PathBuf::from(r"C:\Old\betterrecall-mcp.exe");
    let new_relay = sample_relay();
    let old_esc = old_relay.to_string_lossy().replace('\\', "\\\\");
    let new_str = new_relay.to_string_lossy().into_owned();

    let cursor_dir = env.home.join(".cursor");
    fs::create_dir_all(&cursor_dir).unwrap();
    let cursor_cfg = cursor_dir.join("mcp.json");
    let json_init = format!(
        "{{\n  \"mcpServers\": {{\n    \"betterrecall\": {{\n      \"command\": \"{old_esc}\",\n      \"args\": [],\n      \"env\": {{\"CUSTOM\": \"keep\"}},\n      \"disabled\": true\n    }}\n  }}\n}}\n"
    );
    fs::write(&cursor_cfg, &json_init).unwrap();

    assert_eq!(
        add(&env, "cursor", &old_relay, None).unwrap().kind,
        ChangeKind::Unchanged
    );
    assert_eq!(
        add(&env, "cursor", &new_relay, None).unwrap().kind,
        ChangeKind::Updated
    );
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cursor_cfg).unwrap()).unwrap();
    assert_eq!(parsed["mcpServers"]["betterrecall"]["command"], new_str);
    assert_eq!(parsed["mcpServers"]["betterrecall"]["args"], serde_json::json!([]));
    assert_eq!(parsed["mcpServers"]["betterrecall"]["disabled"], true);
    assert_eq!(parsed["mcpServers"]["betterrecall"]["env"]["CUSTOM"], "keep");

    let vscode_dir = env.appdata.join("Code").join("User");
    fs::create_dir_all(&vscode_dir).unwrap();
    let vscode_cfg = vscode_dir.join("mcp.json");
    let jsonc_init = format!(
        "{{\n  \"servers\": {{\n    \"betterrecall\": {{\n      // user comment\n      \"type\": \"stdio\",\n      \"command\": \"{old_esc}\",\n      \"args\": [],\n      \"env\": {{\"TOKEN\": \"abc\"}},\n      \"disabled\": true\n    }}\n  }}\n}}\n"
    );
    fs::write(&vscode_cfg, &jsonc_init).unwrap();

    assert_eq!(
        add(&env, "vscode", &old_relay, None).unwrap().kind,
        ChangeKind::Unchanged
    );
    assert_eq!(
        add(&env, "vscode", &new_relay, None).unwrap().kind,
        ChangeKind::Updated
    );
    let vscode_after = fs::read_to_string(&vscode_cfg).unwrap();
    assert!(vscode_after.contains("// user comment"));
    assert!(vscode_after.contains("\"disabled\": true"));
    assert!(vscode_after.contains("\"TOKEN\": \"abc\""));
    assert!(vscode_after.contains("\"type\": \"stdio\""));
    assert_eq!(
        add(&env, "vscode", &new_relay, None).unwrap().kind,
        ChangeKind::Unchanged
    );

    let codex_dir = env.home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let codex_cfg = codex_dir.join("config.toml");
    let toml_init = format!(
        "[mcp_servers.betterrecall]\n# keep user note\ncommand = \"{old_esc}\"\nargs = []\nenabled = false\nenv = {{ FOO = \"bar\" }}\n"
    );
    fs::write(&codex_cfg, &toml_init).unwrap();

    assert_eq!(
        add(&env, "codex", &old_relay, None).unwrap().kind,
        ChangeKind::Unchanged
    );
    assert_eq!(
        add(&env, "codex", &new_relay, None).unwrap().kind,
        ChangeKind::Updated
    );
    let toml_after = fs::read_to_string(&codex_cfg).unwrap();
    assert!(toml_after.contains("# keep user note"));
    assert!(toml_after.contains("enabled = false"));
    assert!(toml_after.contains("FOO = \"bar\""));
    assert_eq!(
        add(&env, "codex", &new_relay, None).unwrap().kind,
        ChangeKind::Unchanged
    );
}

#[test]
fn backup_keeps_original_content_and_ignores_readonly_existing_backup() {
    let _why = br_testwhy::why!("3228960: a second edit overwrote the user's original .bak-betterrecall backup; the first backup must stay untouched even if read-only");
    let tmp = new_test_dir("br-mcp-bak-");
    let env = env_in(tmp.path());
    let relay = sample_relay();

    let dir = env.home.join(".cursor");
    fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("mcp.json");
    let original = "{\n  \"mcpServers\": {},\n  \"original\": true\n}\n";
    fs::write(&cfg, original).unwrap();

    let added = add(&env, "cursor", &relay, None).expect("first add");
    let bak = added.backup.expect("backup created");
    assert_eq!(fs::read_to_string(&bak).unwrap(), original);

    let mut perms = fs::metadata(&bak).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&bak, perms).unwrap();

    let removed = remove(&env, "cursor").expect("remove with readonly backup");
    assert_eq!(removed.kind, ChangeKind::Removed);

    let readded = add(&env, "cursor", &relay, None).expect("second add with readonly backup");
    assert_eq!(readded.kind, ChangeKind::Added);
    assert_eq!(fs::read_to_string(&bak).unwrap(), original);

    let mut perms = fs::metadata(&bak).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(&bak, perms).unwrap();
}

#[test]
fn write_through_symlink_preserves_symlink_and_backs_up_next_to_target() {
    let _why = br_testwhy::why!("3228960: atomic rename over a symlink replaced it with a regular file; edits must write through symlinks and back up next to the target");
    let tmp = new_test_dir("br-mcp-sym-");
    let env = env_in(tmp.path());
    let relay = sample_relay();

    let target_dir = tmp.path().join("dotfiles");
    fs::create_dir_all(&target_dir).unwrap();
    let target = target_dir.join("cursor-mcp.json");
    let original = "{\n  \"mcpServers\": {}\n}\n";
    fs::write(&target, original).unwrap();

    let cursor_dir = env.home.join(".cursor");
    fs::create_dir_all(&cursor_dir).unwrap();
    let link = cursor_dir.join("mcp.json");

    if let Err(e) = std::os::windows::fs::symlink_file(&target, &link) {
        eprintln!("skipping symlink test (symlink_file unavailable): {e}");
        return;
    }

    let res = add(&env, "cursor", &relay, None).expect("add through symlink");
    assert_eq!(res.kind, ChangeKind::Added);
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "symlink was replaced with a regular file"
    );

    let target_text = fs::read_to_string(&target).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&target_text).unwrap();
    assert_eq!(
        parsed["mcpServers"]["betterrecall"]["command"],
        relay.to_string_lossy().as_ref()
    );

    let target_bak = target_dir.join("cursor-mcp.json.bak-betterrecall");
    assert!(target_bak.is_file(), "backup not next to target");
    assert_eq!(fs::read_to_string(&target_bak).unwrap(), original);
    assert!(
        !cursor_dir.join("mcp.json.bak-betterrecall").exists(),
        "backup should not be next to symlink"
    );
    assert_no_temp_files(&target_dir);
    assert_no_temp_files(&cursor_dir);
}

#[test]
fn non_default_home_env_in_json_toml_and_snippets() {
    let _why = br_testwhy::why!("3228960: non-default data homes launched the MCP server on the default folder; every config entry and snippet must include env.BETTERRECALL_HOME");
    let tmp = new_test_dir("br-mcp-homeenv-");
    let env = env_in(tmp.path());
    let relay = sample_relay();
    let custom_home = r"K:\Custom Home\BetterRecall";
    let server_env = Some(("BETTERRECALL_HOME", custom_home));

    let cursor_dir = env.home.join(".cursor");
    fs::create_dir_all(&cursor_dir).unwrap();
    let cursor_cfg = cursor_dir.join("mcp.json");
    let relay_esc = relay.to_string_lossy().replace('\\', "\\\\");
    let initial = format!(
        "{{\n  \"mcpServers\": {{\n    \"betterrecall\": {{\n      \"command\": \"{relay_esc}\",\n      \"args\": [],\n      \"env\": {{\"KEEP_ME\": \"1\"}}\n    }}\n  }}\n}}\n"
    );
    fs::write(&cursor_cfg, &initial).unwrap();

    let st = list(&env, &relay, server_env)
        .into_iter()
        .find(|s| s.id == "cursor")
        .unwrap();
    assert_eq!(
        st.state,
        EntryState::Present {
            command: Some(relay.to_string_lossy().into_owned()),
            matches: false,
        }
    );
    assert_eq!(
        add(&env, "cursor", &relay, server_env).unwrap().kind,
        ChangeKind::Updated
    );
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cursor_cfg).unwrap()).unwrap();
    assert_eq!(
        parsed["mcpServers"]["betterrecall"]["env"]["BETTERRECALL_HOME"],
        custom_home
    );
    assert_eq!(parsed["mcpServers"]["betterrecall"]["env"]["KEEP_ME"], "1");
    assert_eq!(
        add(&env, "cursor", &relay, server_env).unwrap().kind,
        ChangeKind::Unchanged
    );

    let codex_dir = env.home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let codex_cfg = codex_dir.join("config.toml");
    let toml_init = format!(
        "[mcp_servers.betterrecall]\ncommand = \"{relay_esc}\"\nargs = []\nenv = {{ OTHER = \"yes\" }}\n"
    );
    fs::write(&codex_cfg, &toml_init).unwrap();

    assert_eq!(
        add(&env, "codex", &relay, server_env).unwrap().kind,
        ChangeKind::Updated
    );
    let toml_after = fs::read_to_string(&codex_cfg).unwrap();
    assert!(toml_after.contains("OTHER = \"yes\""));
    assert!(toml_after.contains("BETTERRECALL_HOME"));
    assert_eq!(
        add(&env, "codex", &relay, server_env).unwrap().kind,
        ChangeKind::Unchanged
    );

    let cc = snippet(&env, "claude-code", &relay, server_env).unwrap();
    let cmd = cc.command.expect("claude-code command");
    assert!(cmd.contains(&format!("-e BETTERRECALL_HOME=\"{custom_home}\"")));

    let dsh = snippet(&env, "deepseek-harness", &relay, server_env).unwrap();
    assert!(dsh.text.contains("env:"));
    assert!(dsh.text.contains("BETTERRECALL_HOME:"));
    assert!(dsh.text.contains(custom_home));

    let zed = snippet(&env, "zed", &relay, server_env).unwrap();
    assert!(zed.text.contains("\"env\""));
    assert!(zed.text.contains("\"BETTERRECALL_HOME\""));

    let cline = snippet(&env, "cline", &relay, server_env).unwrap();
    let cline_json: serde_json::Value = serde_json::from_str(&cline.text).expect("valid json");
    assert_eq!(
        cline_json["mcpServers"]["betterrecall"]["env"]["BETTERRECALL_HOME"],
        custom_home
    );
}

#[test]
fn gemini_cli_accepts_and_preserves_jsonc_comments() {
    let _why = br_testwhy::why!("3228960: gemini-cli treated commented settings.json as unreadable; it must parse and edit as JSONC while preserving comments");
    let tmp = new_test_dir("br-mcp-gemini-");
    let env = env_in(tmp.path());
    let relay = sample_relay();

    let dir = env.home.join(".gemini");
    fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("settings.json");
    let original = concat!(
        "// Gemini CLI settings\n",
        "{\n",
        "  /* theme comment */\n",
        "  \"theme\": \"dark\",\n",
        "  \"mcpServers\": {}\n",
        "}\n"
    );
    fs::write(&cfg, original).unwrap();

    let res = add(&env, "gemini-cli", &relay, None).expect("add gemini-cli with comments");
    assert_eq!(res.kind, ChangeKind::Added);
    let after = fs::read_to_string(&cfg).unwrap();
    assert!(after.contains("// Gemini CLI settings"));
    assert!(after.contains("/* theme comment */"));
    assert!(after.contains("\"betterrecall\""));
}

#[test]
fn switching_back_to_default_home_clears_stale_home_env_s6_6() {
    let _why = br_testwhy::why!("S6-6 (2086149): switching back to default home left stale BETTERRECALL_HOME in client configs; list must report matches false and add must remove it");
    let tmp = new_test_dir("br-mcp-defhome-");
    let env = env_in(tmp.path());
    let custom_relay = PathBuf::from(r"K:\Custom Home\BetterRecall\app\bin\betterrecall-mcp.exe");
    let default_relay = sample_relay();
    let custom_env = Some(("BETTERRECALL_HOME", r"K:\Custom Home\BetterRecall"));

    let cursor_dir = env.home.join(".cursor");
    fs::create_dir_all(&cursor_dir).unwrap();
    let cursor_cfg = cursor_dir.join("mcp.json");
    assert_eq!(
        add(&env, "cursor", &custom_relay, custom_env).unwrap().kind,
        ChangeKind::Added
    );
    let mut parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cursor_cfg).unwrap()).unwrap();
    parsed["mcpServers"]["betterrecall"]["env"]["KEEP"] = serde_json::json!("yes");
    fs::write(&cursor_cfg, serde_json::to_string_pretty(&parsed).unwrap()).unwrap();

    assert_eq!(
        add(&env, "cursor", &default_relay, custom_env).unwrap().kind,
        ChangeKind::Updated
    );
    let st = list(&env, &default_relay, None)
        .into_iter()
        .find(|s| s.id == "cursor")
        .unwrap();
    assert_eq!(
        st.state,
        EntryState::Present {
            command: Some(default_relay.to_string_lossy().into_owned()),
            matches: false,
        }
    );

    assert_eq!(
        add(&env, "cursor", &default_relay, None).unwrap().kind,
        ChangeKind::Updated
    );
    let after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cursor_cfg).unwrap()).unwrap();
    assert!(
        after["mcpServers"]["betterrecall"]["env"]
            .get("BETTERRECALL_HOME")
            .is_none()
    );
    assert_eq!(after["mcpServers"]["betterrecall"]["env"]["KEEP"], "yes");
    assert_eq!(
        add(&env, "cursor", &default_relay, None).unwrap().kind,
        ChangeKind::Unchanged
    );

    let claude_dir = env.appdata.join("Claude");
    fs::create_dir_all(&claude_dir).unwrap();
    let claude_cfg = claude_dir.join("claude_desktop_config.json");
    assert_eq!(
        add(&env, "claude-desktop", &default_relay, custom_env)
            .unwrap()
            .kind,
        ChangeKind::Added
    );
    assert_eq!(
        add(&env, "claude-desktop", &default_relay, None)
            .unwrap()
            .kind,
        ChangeKind::Updated
    );
    let claude_after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&claude_cfg).unwrap()).unwrap();
    assert!(claude_after["mcpServers"]["betterrecall"].get("env").is_none());

    let codex_dir = env.home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let codex_cfg = codex_dir.join("config.toml");
    let relay_esc = default_relay.to_string_lossy().replace('\\', "\\\\");
    let toml_init = format!(
        "[mcp_servers.betterrecall]\ncommand = \"{relay_esc}\"\nargs = []\nenv = {{ BETTERRECALL_HOME = \"K:\\\\Old\", OTHER = \"1\" }}\n"
    );
    fs::write(&codex_cfg, &toml_init).unwrap();

    let codex_st = list(&env, &default_relay, None)
        .into_iter()
        .find(|s| s.id == "codex")
        .unwrap();
    assert_eq!(
        codex_st.state,
        EntryState::Present {
            command: Some(default_relay.to_string_lossy().into_owned()),
            matches: false,
        }
    );
    assert_eq!(
        add(&env, "codex", &default_relay, None).unwrap().kind,
        ChangeKind::Updated
    );
    let toml_after = fs::read_to_string(&codex_cfg).unwrap();
    assert!(!toml_after.contains("BETTERRECALL_HOME"));
    assert!(toml_after.contains("OTHER = \"1\""));
    assert_eq!(
        add(&env, "codex", &default_relay, None).unwrap().kind,
        ChangeKind::Unchanged
    );

    fs::write(
        &codex_cfg,
        format!(
            "[mcp_servers.betterrecall]\ncommand = \"{relay_esc}\"\nargs = []\nenv = {{ BETTERRECALL_HOME = \"K:\\\\Old\" }}\n"
        ),
    )
    .unwrap();
    assert_eq!(
        add(&env, "codex", &default_relay, None).unwrap().kind,
        ChangeKind::Updated
    );
    let toml_clean = fs::read_to_string(&codex_cfg).unwrap();
    assert!(!toml_clean.contains("BETTERRECALL_HOME"));
    assert!(!toml_clean.contains("env"));
}

#[test]
fn d5_backup_reported_only_when_written_this_time() {
    let _why = br_testwhy::why!("D5 (8d46ade): every write printed a new-backup note even when keeping the first backup; backup_note must distinguish created vs kept backup");
    let tmp = new_test_dir("br-mcp-d5-");
    let env = env_in(tmp.path());
    let relay = sample_relay();

    let dir = env.home.join(".codex");
    fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("config.toml");
    fs::write(&cfg, "[mcp_servers.a]\ncommand = \"a.exe\"\n").unwrap();

    let first = add(&env, "codex", &relay, None).expect("first add");
    let bak = first.backup.clone().expect("first edit writes a backup");
    assert!(first.kept_backup.is_none());
    assert_eq!(
        first.backup_note().unwrap(),
        format!(" (backup: {})", bak.display())
    );

    let mut text = fs::read_to_string(&cfg).unwrap();
    text.push_str("\n[mcp_servers.b]\ncommand = \"b.exe\"\n");
    fs::write(&cfg, &text).unwrap();
    let removed = remove(&env, "codex").expect("remove");
    assert_eq!(removed.kind, ChangeKind::Removed);
    assert!(removed.backup.is_none(), "no new backup was written");
    assert_eq!(removed.kept_backup.as_deref(), Some(bak.as_path()));
    let note = removed.backup_note().unwrap();
    assert!(note.contains("first edit kept"), "{note}");
    assert!(!fs::read_to_string(&bak).unwrap().contains("mcp_servers.b"));

    let again = remove(&env, "codex").expect("remove again");
    assert_eq!(again.kind, ChangeKind::NotPresent);
    assert_eq!(again.backup_note(), None);
}

fn claude_path(env: &ClientEnv) -> PathBuf {
    let st = list(env, &sample_relay(), None)
        .into_iter()
        .find(|s| s.id == "claude-desktop")
        .unwrap();
    match st.kind {
        ClientKind::File { path, .. } => path,
        ClientKind::Snippet => panic!("claude-desktop is a file client"),
    }
}

#[test]
fn d6_claude_desktop_msix_path_selection() {
    let _why = br_testwhy::why!("D6 (8d46ade): Store Claude Desktop reads LocalCache\\Roaming\\Claude instead of %APPDATA%\\Claude; path selection must detect MSIX packages");
    let tmp = new_test_dir("br-mcp-d6-");
    let mut env = env_in(tmp.path());
    let local = tmp.path().join("local");
    env.local_appdata = Some(local.clone());
    let classic_dir = env.appdata.join("Claude");
    let pkg = local.join("Packages").join("Claude_pzs8sxrjxfjjc");
    let private_dir = pkg.join("LocalCache").join("Roaming").join("Claude");

    assert_eq!(
        claude_path(&env),
        classic_dir.join("claude_desktop_config.json")
    );

    fs::create_dir_all(&pkg).unwrap();
    fs::create_dir_all(local.join("Packages").join("Other.App_123")).unwrap();
    assert_eq!(
        claude_path(&env),
        private_dir.join("claude_desktop_config.json")
    );
    let added = add(&env, "claude-desktop", &sample_relay(), None).expect("add msix");
    assert_eq!(added.path, private_dir.join("claude_desktop_config.json"));
    assert!(added.path.is_file());
    assert!(!classic_dir.exists());
    fs::remove_dir_all(&private_dir).unwrap();

    fs::create_dir_all(&classic_dir).unwrap();
    assert_eq!(
        claude_path(&env),
        classic_dir.join("claude_desktop_config.json")
    );

    fs::create_dir_all(&private_dir).unwrap();
    assert_eq!(
        claude_path(&env),
        private_dir.join("claude_desktop_config.json")
    );

    env.local_appdata = None;
    assert_eq!(
        claude_path(&env),
        classic_dir.join("claude_desktop_config.json")
    );
}

fn fake_install(root: &Path, home: &Path, record: bool) -> PathBuf {
    let install = root.join("install");
    fs::create_dir_all(&install).unwrap();
    fs::write(install.join("BetterRecall.Agent.exe"), b"agent").unwrap();
    fs::write(install.join("betterrecall-mcp.exe"), b"mcp").unwrap();
    let relay = home.join("app").join("bin").join("betterrecall-mcp.exe");
    fs::create_dir_all(relay.parent().unwrap()).unwrap();
    fs::write(&relay, b"relay").unwrap();
    if record {
        fs::write(
            br_mcp_clients::relay_install_file(&relay),
            install.to_string_lossy().as_bytes(),
        )
        .unwrap();
    }
    relay
}

#[test]
fn d3_add_for_checks_relay_and_install_record() {
    let _why = br_testwhy::why!("D3 (8d46ade): dev or moved homes got broken entries when relay or install.path was missing; add_for must refuse unusable relays without writing");
    let tmp = new_test_dir("br-mcp-d3-");
    let env = env_in(tmp.path());
    fs::create_dir_all(env.home.join(".cursor")).unwrap();
    let home = tmp.path().join("brhome");
    let relay = home.join("app").join("bin").join("betterrecall-mcp.exe");
    let cfg = env.home.join(".cursor").join("mcp.json");

    let target = McpTarget::new(&home, relay.clone(), false);
    let err = add_for(&env, "cursor", &target).unwrap_err();
    assert!(matches!(err, ClientError::RelayUnusable(_)), "{err}");
    assert!(err.to_string().contains("not at"), "{err}");
    assert!(!cfg.exists());

    assert!(matches!(
        add_for(&env, "nope", &target).unwrap_err(),
        ClientError::UnknownClient(_)
    ));

    fake_install(tmp.path(), &home, false);
    let err = add_for(&env, "cursor", &target).unwrap_err();
    assert!(err.to_string().contains("no install record"), "{err}");
    assert!(!cfg.exists());

    let default_target = McpTarget::new(&home, relay.clone(), true);
    assert!(default_target.check_relay().is_ok());

    fs::write(
        br_mcp_clients::relay_install_file(&relay),
        tmp.path().join("gone").to_string_lossy().as_bytes(),
    )
    .unwrap();
    let err = add_for(&env, "cursor", &target).unwrap_err();
    assert!(
        err.to_string()
            .contains("holds no BetterRecall installation"),
        "{err}"
    );

    fake_install(tmp.path(), &home, true);
    let ch = add_for(&env, "cursor", &target).expect("add_for");
    assert_eq!(ch.kind, ChangeKind::Added);
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
    let entry = &parsed["mcpServers"]["betterrecall"];
    assert_eq!(entry["command"], relay.to_string_lossy().as_ref());
    assert_eq!(
        entry["env"]["BETTERRECALL_HOME"],
        home.to_string_lossy().as_ref()
    );
}

#[test]
fn c4_remove_entries_into_home_only() {
    let _why = br_testwhy::why!("C4 (8d46ade): uninstall left stale betterrecall entries in AI client configs; remove_entries_into must remove only entries pointing into that home");
    let tmp = new_test_dir("br-mcp-c4-");
    let env = env_in(tmp.path());
    let home = tmp.path().join("BR Home");
    let our_relay = home.join("app").join("bin").join("betterrecall-mcp.exe");
    let other_relay = tmp.path().join("other").join("betterrecall-mcp.exe");

    fs::create_dir_all(env.appdata.join("Claude")).unwrap();
    fs::create_dir_all(env.home.join(".codex")).unwrap();
    fs::create_dir_all(env.home.join(".cursor")).unwrap();
    let claude_cfg = env
        .appdata
        .join("Claude")
        .join("claude_desktop_config.json");
    fs::write(
        &claude_cfg,
        "{\n  \"mcpServers\": {\n    \"keep\": {\"command\": \"k.exe\"}\n  }\n}\n",
    )
    .unwrap();
    add(&env, "claude-desktop", &our_relay, None).unwrap();
    add(&env, "codex", &our_relay, Some(("BETTERRECALL_HOME", "x"))).unwrap();
    add(&env, "cursor", &other_relay, None).unwrap();
    let claude_bak = PathBuf::from(format!("{}.bak-betterrecall", claude_cfg.display()));
    assert!(claude_bak.is_file());

    let results = br_mcp_clients::remove_entries_into(&env, &home);
    let mut ids: Vec<_> = results.iter().map(|(id, _)| *id).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["claude-desktop", "codex"]);
    for (id, r) in &results {
        assert_eq!(
            r.as_ref().expect("removed").kind,
            ChangeKind::Removed,
            "{id}"
        );
    }

    let claude_text = fs::read_to_string(&claude_cfg).unwrap();
    assert!(!claude_text.contains("betterrecall\""), "{claude_text}");
    assert!(claude_text.contains("\"keep\""));
    assert!(claude_bak.is_file(), "user's backup is left in place");
    assert!(
        !fs::read_to_string(env.home.join(".codex").join("config.toml"))
            .unwrap()
            .contains("betterrecall")
    );
    assert!(
        fs::read_to_string(env.home.join(".cursor").join("mcp.json"))
            .unwrap()
            .contains("betterrecall")
    );

    assert!(br_mcp_clients::remove_entries_into(&env, &home).is_empty());
}

#[test]
fn d6_claude_desktop_both_configs_removed_and_newest_used() {
    let _why = br_testwhy::why!("D6 (8d46ade): when both classic and Store Claude Desktop configs exist, newest modified is used and remove/uninstall must clean both files");
    let tmp = new_test_dir("br-mcp-d6b-");
    let mut env = env_in(tmp.path());
    let local = tmp.path().join("local");
    env.local_appdata = Some(local.clone());
    let home = tmp.path().join("BR Home");
    let our_relay = home.join("app").join("bin").join("betterrecall-mcp.exe");
    let classic_dir = env.appdata.join("Claude");
    let private_dir = local
        .join("Packages")
        .join("Claude_pzs8sxrjxfjjc")
        .join("LocalCache")
        .join("Roaming")
        .join("Claude");
    let classic_cfg = classic_dir.join("claude_desktop_config.json");
    let private_cfg = private_dir.join("claude_desktop_config.json");
    fs::create_dir_all(&classic_dir).unwrap();
    fs::create_dir_all(&private_dir).unwrap();

    fs::write(&private_cfg, "{\n  \"mcpServers\": {}\n}\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(60));
    fs::write(&classic_cfg, "{\n  \"mcpServers\": {}\n}\n").unwrap();
    assert_eq!(claude_path(&env), classic_cfg);
    let added = add(&env, "claude-desktop", &our_relay, None).unwrap();
    assert_eq!(added.path, classic_cfg);

    std::thread::sleep(std::time::Duration::from_millis(60));
    fs::write(
        &private_cfg,
        format!(
            "{{\n  \"mcpServers\": {{\n    \"betterrecall\": {{\"command\": {}}}\n  }}\n}}\n",
            serde_json::to_string(&our_relay.to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    assert_eq!(claude_path(&env), private_cfg);

    let results = br_mcp_clients::remove_entries_into(&env, &home);
    let mut paths: Vec<_> = results
        .iter()
        .map(|(id, r)| {
            assert_eq!(*id, "claude-desktop");
            let c = r.as_ref().expect("removed");
            assert_eq!(c.kind, ChangeKind::Removed);
            c.path.clone()
        })
        .collect();
    paths.sort();
    let mut want = vec![classic_cfg.clone(), private_cfg.clone()];
    want.sort();
    assert_eq!(paths, want);
    assert!(!fs::read_to_string(&classic_cfg).unwrap().contains("betterrecall"));
    assert!(!fs::read_to_string(&private_cfg).unwrap().contains("betterrecall"));
    assert!(br_mcp_clients::remove_entries_into(&env, &home).is_empty());

    add(&env, "claude-desktop", &our_relay, None).unwrap();
    let main = claude_path(&env);
    let other = if main == classic_cfg { &private_cfg } else { &classic_cfg };
    std::thread::sleep(std::time::Duration::from_millis(60));
    fs::write(&main, "{\n  \"mcpServers\": {}\n}\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(60));
    fs::write(
        other,
        format!(
            "{{\n  \"mcpServers\": {{\n    \"betterrecall\": {{\"command\": {}}}\n  }}\n}}\n",
            serde_json::to_string(&our_relay.to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(60));
    fs::write(&main, "{\n  \"mcpServers\": {}\n}\n").unwrap();
    assert_eq!(claude_path(&env), main);
    let removed = br_mcp_clients::remove(&env, "claude-desktop").unwrap();
    assert_eq!(removed.kind, ChangeKind::Removed);
    assert_eq!(&removed.path, other);
    assert!(!fs::read_to_string(other).unwrap().contains("betterrecall"));
}

#[test]
fn an_empty_config_file_counts_as_a_missing_one_c16() {
    let _why = br_testwhy::why!("0.7.1 C16: adding BetterRecall to a client whose JSON config is an empty file failed with 'root JSON value must be an object'; blank text is treated as no file, and the first backup is still made");
    for blank in [&b""[..], b" \r\n\t", b"\xEF\xBB\xBF", b"\xEF\xBB\xBF\r\n"] {
        let tmp = new_test_dir("br-mcp-blank-");
        let env = env_in(tmp.path());
        let relay = sample_relay();
        let dir = env.home.join(".cursor");
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("mcp.json");
        fs::write(&cfg, blank).unwrap();
        let state = || {
            br_mcp_clients::list(&env, &relay, None)
                .into_iter()
                .find(|c| c.id == "cursor")
                .unwrap()
                .state
        };
        assert!(matches!(state(), EntryState::Absent), "{blank:?}");
        let gone = remove(&env, "cursor").expect("remove");
        assert_eq!(ChangeKind::NotPresent, gone.kind);
        assert_eq!(blank, fs::read(&cfg).unwrap());
        let added = add(&env, "cursor", &relay, None).expect("add");
        assert_eq!(ChangeKind::Added, added.kind);
        assert_eq!(blank, fs::read(added.backup.expect("backup")).unwrap());
        assert!(matches!(state(), EntryState::Present { matches: true, .. }));
        assert_eq!(blank.starts_with(b"\xEF\xBB\xBF"), fs::read(&cfg).unwrap().starts_with(b"\xEF\xBB\xBF"));
    }
}

#[test]
fn a_config_changed_during_the_retries_is_kept_s21_e5() {
    let _why = br_testwhy::why!("s21 E5: while another program held a client's config, Add retried and then replaced it with text made from the old file, so a server entry that program had just saved was lost; the file is compared before every try");
    use std::io::Write as _;
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = new_test_dir("changed-config");
    let env = env_in(tmp.path());
    let config = env.home.join(".cursor").join("mcp.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "{}").unwrap();
    let mut held = fs::OpenOptions::new().write(true).share_mode(3).open(&config).unwrap();
    let add_env = env.clone();
    let adding = std::thread::spawn(move || add(&add_env, "cursor", &sample_relay(), None));
    std::thread::sleep(std::time::Duration::from_millis(150));
    held.write_all(br#"{"mcpServers":{"other":{"command":"x"}}}"#).unwrap();
    drop(held);
    let res = adding.join().unwrap();
    let now = fs::read_to_string(&config).unwrap();
    assert!(now.contains("\"other\""), "{res:?}: {now}");
    assert_eq!(res.is_ok(), now.contains("betterrecall"), "{res:?}: {now}");
    assert_no_temp_files(config.parent().unwrap());
    assert!(add(&env, "cursor", &sample_relay(), None).is_ok());
    let both = fs::read_to_string(&config).unwrap();
    assert!(both.contains("\"other\"") && both.contains("betterrecall"));
}

#[test]
fn a_failed_write_leaves_no_new_backup_s21_e17() {
    let _why = br_testwhy::why!("s21 E17: when a client's config could not be replaced, Add failed but left a new .bak-betterrecall file; a backup made by the failed call is removed, an older one stays");
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = new_test_dir("failed-write");
    let env = env_in(tmp.path());
    let config = env.home.join(".cursor").join("mcp.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "{}").unwrap();
    let bak = config.with_file_name("mcp.json.bak-betterrecall");
    let held = fs::OpenOptions::new().read(true).share_mode(3).open(&config).unwrap();
    assert!(matches!(add(&env, "cursor", &sample_relay(), None), Err(ClientError::Io { .. })));
    assert!(!bak.exists());

    fs::write(&bak, "older").unwrap();
    assert!(add(&env, "cursor", &sample_relay(), None).is_err());
    assert_eq!("older", fs::read_to_string(&bak).unwrap());
    drop(held);
    assert_no_temp_files(config.parent().unwrap());
    assert!(add(&env, "cursor", &sample_relay(), None).is_ok());
}

#[test]
fn claude_code_command_puts_the_name_before_the_env_option_s21_e4() {
    let _why = br_testwhy::why!("s21 E4: -e takes several values and swallowed the server name, so with a moved data folder the shown command failed with 'Invalid environment variable format: betterrecall'; the name comes first");
    let tmp = new_test_dir("snippet-env");
    let env = env_in(tmp.path());
    let relay = sample_relay();
    let cmd = snippet(&env, "claude-code", &relay, Some(("BETTERRECALL_HOME", "D:\\My data")))
        .unwrap()
        .command
        .unwrap();
    assert_eq!(
        cmd,
        format!(
            "claude mcp add --scope user betterrecall -e BETTERRECALL_HOME=\"D:\\My data\" -- \"{}\"",
            relay.display()
        )
    );
}
