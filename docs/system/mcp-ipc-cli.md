# MCP, scripts and the command line

This page describes how other programs talk to BetterRecall and what they are allowed to do.

## What it does

Scripts can search and control BetterRecall through a pipe or the command `betterrecall`. AI clients such as Claude Desktop, VS Code or Codex can use it through MCP. Both are off by default. Since 0.8.0 a program must be approved before it reads the history. The user can allow it for 15 minutes or always, or block it. An HTTP server for local programs belongs to Recall Gate.

## How it works

### Ways in

| Way | Turned on by | For |
|---|---|---|
| UI pipe | Always there | The window program only |
| Public pipe | `ipc.enabled` | Scripts, the command line, [add-ons](addons.md) |
| MCP pipe | `mcp.enabled` | The MCP server only |
| HTTP on 127.0.0.1 | `gate.enabled` and `integrations.localApi` | Local programs. See the [localhost API](recall-gate/localhost-api.md) |

A pipe accepts only programs of the same Windows user in the same session with at least medium integrity, and never over the network. The UI and MCP pipes also check that the program is the installed one and that its file matches the signed list. The client checks the agent in the same way.

A request is one line of text. The answer is one line of JSON: `{"ok":true,"data":...}` or `{"ok":false,"error":"..."}`. Requests may have 4,096 bytes, `gate` requests 128 KB, and requests on the UI pipe 64 KB.

### Checks for a read

1. Is the way turned on?
2. Is the history unlocked, or does `ipc.workWhileLocked` allow it? After a lock by the user nothing is read.
3. Is the program blocked?
4. Since 0.8.0: is it approved? If not, the answer is `approval_pending` and a window asks. No answer counts as no. After a refusal BetterRecall does not ask again for 10 minutes.
5. Is the rate limit kept? Searches are limited to 60 per minute.

Every read is in the audit log. For searches it stores a keyed hash, not the words.

### Who asks

BetterRecall looks at the process, its start time, its signer or file hash and its parent programs. A signed program is known by its signer and file name; when the original name in its signed version data differs, that name counts too. A name that a program gives itself is shown as a claim. A script can get a lasting approval only if it is one file with a full path. When the file changes, the approval is gone.

### MCP

The AI client starts the relay in the data folder. The relay starts the server in the program folder and starts it again after an update. The agent decides about every call. Text in answers is marked as untrusted content, and since 0.8.0 private values in it are replaced.

| Tool | Default | Question |
|---|---|---|
| `search_history`, `get_capture`, `app_timeline`, `get_transcript`, `list_apps`, `list_replays`, `capture_neighbors` | On | Since 0.8.0 one approval for all: 15 minutes, always or no. In 0.7.1 no question |
| `recall_status`, `lock` | On | None |
| `wiki` (0.8.0) | On | None. It reads the user guide, not the history |
| `get_images`, `get_app_screenshot`, `capture_app_now`, `get_replay_frames` | Off | Once or 15 minutes |
| `save_replay` | Off | Once or always |
| `pause_capture`, `change_settings` | Off | Every call |
| `resume_capture` | Off | None. It ends only a pause by an AI client |
| `gate_docs`, `gate_list`, `gate_get`, `gate_status`, `gate_history` | Off | None |
| `gate_set`, `gate_delete`, `gate_run`, `gate_emit` | Off | Every call. `gate_run` does not ask for rules with `mcp = true` |

`change_settings` can change only a short list of settings and cannot lower a protection.

### Bypass permissions

New in 0.8.0. The user can stop the questions for six groups, each for 5 minutes up to 24 hours or until turned off: other programs, AI clients, screenshots for AI clients, screenshots of rules, text in AI Ask and images in AI Ask. It skips only the question. Tool switches, locks, blocks, redaction and limits stay. A red banner is shown on every page, and every skipped question is logged. Panic ends all bypasses. In 0.7.1 there are two simple switches without a time instead.

### Command line

| Command | What it does |
|---|---|
| `betterrecall ipc <command>` | Sends one command to the public pipe |
| `betterrecall ipc subscribe` | Prints events until it is stopped |
| `betterrecall ipc purge <scope>` | Shows how much will be deleted and asks |
| `betterrecall mcp clients`, `add`, `remove`, `snippet` | Sets up AI clients, without the agent |
| `betterrecall os-check` | Runs the OS Integrity checks |
| `betterrecall wiki` | Prints the user guide (0.8.0) |
| `betterrecall --version` | Version and signer |

Exit codes of `ipc`: 0 success, 1 the agent refused, 2 the agent does not run, 3 scripts are off, 86 damaged program files.

## Features

### Window checks and redaction

| Feature | Code entry point | Notes |
|---|---|---|
| Live app capture & NSFW gate | `rust/crates/br-agent/src/host/capture_app.rs`, `capture_app` | Captures one visible window for an AI client, with exclusions, redaction and the explicit-image filter. If a check cannot run, nothing is sent. |

### Scheduling and link to the worker

| Feature | Code entry point | Notes |
|---|---|---|
| Bypass in tray & notices | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::bypass_tick` | New in 0.8.0. Shows a running bypass in the tray with "Ask again now" and tells the user when it ends. |

### Models, updates and approvals in the agent

| Feature | Code entry point | Notes |
|---|---|---|
| MCP verified caller identity | `rust/crates/br-agent/src/host/mcp_approval.rs`, `McpIdentity::resolve` | Finds the program behind an MCP request through its parent processes. Script programs get no lasting approval unless the script file itself is known. |
| Lasting key of a script | `rust/crates/br-agent/src/host/mcp_approval.rs`, `pinned_script` | New in 0.8.0. A script can get a lasting approval if it is one file with a full path. The approval holds for this content only. |
| MCP approval dispatcher | `rust/crates/br-agent/src/host/mcp_approval.rs`, `McpPrompter::ask` | Opens the approval window, or a Windows dialog if that fails. A lock cancels the question. The Allow button works after 500 ms. |
| Outside caller identity | `rust/crates/br-agent/src/host/mcp_approval.rs`, `describe_caller` | Identifies a program by its process, start time and signer or file hash. Since 0.8.0 the program behind `betterrecall.exe` is identified too. |

### Security, keys and callers

| Feature | Code entry point | Notes |
|---|---|---|
| Read approval | `rust/crates/br-core/src/ipc/command_processor/reads.rs`, `CommandProcessor::read_refused` | New in 0.8.0. Programs and AI clients must be approved before they read the history. One question at a time. |
| Read approval state | `rust/crates/br-core/src/ipc/read_access.rs`, `ReadAccess::verdict` | New in 0.8.0. `ipc.readClients`, `ipc.readBlocked`. Allowed for 15 minutes or always. After 3 refusals in a row there are no new questions for 10 minutes. |
| Block a program | `rust/crates/br-core/src/ipc/command_processor/reads.rs`, `CommandProcessor::block_program` | New in 0.8.0. Blocks a program on every way in: pipe, HTTP, Recall Gate and MCP. |
| Localhost API server | `rust/crates/br-core/src/ipc/local_api.rs`, `LocalApiServer::start` | HTTP server on 127.0.0.1 only. Needs a token, refuses requests from web pages, at most 120 requests per minute. |
| Localhost API routes | `rust/crates/br-core/src/ipc/local_api.rs`, `route` | Status, search, rules, messages and an event stream. Each route runs as one command of the public pipe. |
| Localhost API token | `rust/crates/br-core/src/ipc/local_api_token.rs`, `LocalApiShared` | The token is shown once. Only its hash is stored. |
| Localhost API lifecycle | `rust/crates/br-core/src/ipc/pipe_manager.rs`, `try_create_api` | Runs only while `gate.enabled` and `integrations.localApi` are on. `integrations.localApiPort` 0 picks a free port. |
| Shared image budget | `rust/crates/br-core/src/ipc/image_budget.rs`, `ImageBudget` | 12 MiB of images per minute, shared by MCP and Recall Gate. |
| Bypass permissions | `rust/crates/br-core/src/bypass.rs`, `Bypass::on` | New in 0.8.0. Six features can stop asking for a chosen time. A clock that is set back ends the bypass. |
| Bypass permissions turn on/off | `rust/crates/br-core/src/settings_store.rs`, `SettingsStore::turn_bypass_on` | New in 0.8.0. `security.bypass` changes only through this function, after an identity check. |
| Bypass ends kept | `rust/crates/br-core/src/bypass_ends.rs`, `save` | New in 0.8.0. The end of a bypass is saved first, so a restart does not bring it back. |
| Bypass signature check | `rust/crates/br-core/src/settings_guard.rs`, `SettingsGuard::settle_bypass` | New in 0.8.0. A bypass with a missing or wrong signature is off. |
| Offer for one program | `rust/crates/br-core/src/program_bypass.rs`, `AskKind` | New in 0.8.0. After 5 approvals in 60 seconds BetterRecall offers 5 minutes without questions, or to block the program. |
| Named pipe manager & trust | `rust/crates/br-core/src/ipc/pipe_manager.rs`, `PipeManager::start` | Three pipes: window, public, MCP. Only the same Windows user, no network access, at least medium integrity. |
| PID reuse guard | `rust/crates/br-core/src/ipc/process_info.rs`, `StepClock::bound` | Makes sure that a process number was not reused by another program. |
| Pipe audit rate throttler | `rust/crates/br-core/src/ipc/audit_throttle.rs`, `AuditThrottle::admit` | Joins repeated connection rows in the audit log. |

### Shared security rules

| Feature | Code entry point | Notes |
|---|---|---|
| MCP approval texts | `rust/crates/br-contracts/src/mcp_prompt.rs`, `PromptText` | The texts of the approval window. Since 0.8.0 it says how far redaction is on for pictures. |

### AI functions in the core

| Feature | Code entry point | Notes |
|---|---|---|
| MCP approval & image budget | `rust/crates/br-core/src/ipc/mcp_gate.rs`, `McpGate::granted` | Lasting approvals and approvals for 15 minutes, with a limit for images. Since 0.8.0 a lasting approval needs Windows Hello or the password. |
| MCP approval & bypass | `rust/crates/br-core/src/ipc/command_processor/mcp.rs`, `mcp_authorize` | Decides if a call runs, asks or is skipped by a bypass. Every skipped question is in the audit log. |
| MCP private values hidden | `rust/crates/br-core/src/ipc/command_processor/mcp.rs`, `mask_hits` | New in 0.8.0. Private values in text, titles and sites become `[redacted]` for AI clients. |
| MCP Recall Gate tools | `rust/crates/br-core/src/ipc/command_processor/mcp.rs`, `mcp_gate_prepare` | The approval shows the difference of the rule. The change is checked again after the approval. Rules that need the user's identity are refused. |
| MCP Recall Gate run/emit | `rust/crates/br-core/src/ipc/command_processor/mcp.rs`, `mcp_gate_outside_prepare` | Runs a rule or sends a message. The status and history tools give result classes only. |

### Commands

| Feature | Code entry point | Notes |
|---|---|---|
| `ping` | `rust/crates/br-core/src/ipc/command_processor.rs`, `ping` | All pipes. Tests if the agent answers. |
| `version` | `rust/crates/br-core/src/ipc/command_processor.rs`, `version` | All pipes. Version of the app and of the protocol. |
| `help` | `rust/crates/br-core/src/ipc/command_processor.rs`, `help` | Window and public. The commands that work with the present settings. |
| `status` | `rust/crates/br-core/src/ipc/command_processor.rs`, `status` | All pipes. State, warnings, pause reason. Counts are hidden while locked. |
| `search` | `rust/crates/br-core/src/ipc/command_processor/reading.rs`, `search` | All pipes. Words, vectors or both, with filters and pages. Works with words only when the search model is not ready. |
| `latest` | `rust/crates/br-core/src/ipc/command_processor/reading.rs`, `latest` | All pipes. The newest 1 to 20 captures. |
| `gate` | `rust/crates/br-core/src/ipc/command_processor.rs`, `gate` | Window: all rule functions. Public: `run`, `emit`, `subscribe`, `status`, `list`, `history`, with `gate.enabled`, `gate.allowOutsideTrigger` and an allowed program. |
| Gate subscribe caller check | `rust/crates/br-core/src/ipc/command_processor.rs`, `gate_sub_allowed` | Ends the event stream as soon as the switch is off or the program is blocked. |
| Settings post-steps | `rust/crates/br-core/src/ipc/command_processor.rs`, `CommandProcessor::after_settings_change` | Work after every settings change: privacy log, signature, notification. |
| `integrations` | `rust/crates/br-core/src/ipc/command_processor.rs`, `integrations` | Window only. Names of stored secrets, set and clear. Values are never returned. |
| `get` | `rust/crates/br-core/src/ipc/command_processor.rs`, `get` | All pipes. One capture with its text. |
| `tools` | `rust/crates/br-core/src/ipc/command_processor.rs`, `tools` | MCP only. The enabled tools. |
| `client` | `rust/crates/br-core/src/ipc/command_processor.rs`, `client` | MCP only. The name that the client gives itself. |
| `tool` | `rust/crates/br-core/src/ipc/command_processor.rs`, `tool` | MCP only. Checks the switch, the lock, the arguments and the approval, then runs the tool. |
| `thumb` | `rust/crates/br-core/src/ipc/command_processor/reading.rs`, `thumb` | Window and public (`ipc.allowThumbnails`). A small picture. |
| `subscribe` | `rust/crates/br-core/src/ipc/command_processor.rs`, `subscribe` | Window and public. A stream of status lines and capture events. |
| `pause` | `rust/crates/br-core/src/ipc/command_processor.rs`, `pause` | Window and public (`ipc.allowControl`). |
| `gpu` | `rust/crates/br-core/src/ipc/command_processor.rs`, `gpu` | Window and public. Shows or requests that BetterRecall leaves the graphics card. |
| `resume` | `rust/crates/br-core/src/ipc/command_processor.rs`, `resume` | Window and public. Other programs end only pauses by programs. A pause by the user or the panic key stays. |
| `purge` | `rust/crates/br-core/src/ipc/command_processor/deleting.rs`, `purge` | Window and public (`ipc.allowPurge`). Preview first, then confirm. "All" works only in the window. |
| `unlock` | `rust/crates/br-core/src/ipc/command_processor/unlocking.rs`, `unlock` | Window only. Windows Hello, password or passphrase. |
| `lock` | `rust/crates/br-core/src/ipc/command_processor.rs`, `lock` | Window and public. Locks at once. |
| `presence` | `rust/crates/br-core/src/ipc/command_processor.rs`, `presence` | Window only. Tells the agent if the window is in front. |
| `hello-owner` | `rust/crates/br-core/src/ipc/command_processor.rs`, `hello-owner` | Window only. Gives the window for the Windows Hello prompt. |
| `confirm-presence` | `rust/crates/br-core/src/ipc/command_processor.rs`, `confirm-presence` | Window only. Identity check that holds for 60 seconds. |
| `consent` | `rust/crates/br-core/src/ipc/command_processor.rs`, `consent` | Window only. Consent to capture. |
| `panic` | `rust/crates/br-core/src/ipc/command_processor.rs`, `panic` | Window only. Since 0.8.0 the first call locks and a second within 10 seconds deletes. |
| `bench` | `rust/crates/br-core/src/ipc/command_processor.rs`, `BENCH_REMOVED` | Removed in 0.8.0. Every form answers that the benchmark is gone. |
| `settings` | `rust/crates/br-core/src/ipc/command_processor.rs`, `settings` | Window only. Read, change and reset the settings. |
| `performance` | `rust/crates/br-core/src/ipc/command_processor.rs`, `performance` | Window only. Estimate of the daily use per preset. |
| `timeline` | `rust/crates/br-core/src/ipc/command_processor/reading.rs`, `timeline` | Window only. Captures of a time range. Since 0.8.0 also the number per day. |
| `pauses` | `rust/crates/br-core/src/ipc/command_processor/reading.rs`, `pauses` | Window and public. When capture was paused. |
| `keyframe` | `rust/crates/br-core/src/ipc/command_processor/reading.rs`, `keyframe` | Window only. One image in full size. |
| `info` | `rust/crates/br-core/src/ipc/command_processor.rs`, `info` | Window only. Details of one capture. |
| `replay` | `rust/crates/br-core/src/ipc/command_processor/tasks.rs`, `replay` | Window and public (`save` needs `ipc.allowControl`, `list` needs an unlocked history). Export and delete in the window only. |
| `audit` | `rust/crates/br-core/src/ipc/command_processor.rs`, `audit` | Window only. The audit log. |
| `facets` | `rust/crates/br-core/src/ipc/command_processor/reading.rs`, `facets` | Window only. Most used apps and sites. |
| `history` | `rust/crates/br-core/src/ipc/command_processor/reading.rs`, `history` | Window only. Search history. |
| `password` | `rust/crates/br-core/src/ipc/command_processor.rs`, `password` | Window only. Set, change, clear and reset the unlock password. |
| `passphrase` | `rust/crates/br-core/src/ipc/command_processor.rs`, `passphrase` | Window only. Checks or sets the passphrase of the data key. |
| `recovery` | `rust/crates/br-core/src/ipc/command_processor.rs`, `recovery` | Window only. Create, remove and use the recovery code. |
| `notice` | `rust/crates/br-core/src/ipc/command_processor.rs`, `notice` | Window only. Closes certain warnings. |
| `capture` | `rust/crates/br-core/src/ipc/command_processor.rs`, `capture` | Window only. Tests again if borderless screenshots are allowed. |
| `ocr` | `rust/crates/br-core/src/ipc/command_processor.rs`, `ocr` | Window only. Tries text recognition again. |
| `reindex` | `rust/crates/br-core/src/ipc/command_processor.rs`, `reindex` | Window only. Starts and stops the update of older captures. `reindex one <id>` reads one capture again first (0.8.0), for "Select text". The places of the letters go only to the window, never to AI apps or the command line. |
| `embedding-switch-estimate` | `rust/crates/br-core/src/ipc/command_processor.rs`, `embedding-switch-estimate` | Window only. How long a change of the search model would take. |
| `ai` | `rust/crates/br-core/src/ipc/command_processor.rs`, `ai` | Window only. State, key, local servers and AI Rule Assist. |
| `describe` | `rust/crates/br-core/src/ipc/command_processor/ai.rs`, `describe` | Window only. Preview and send of one screenshot. The preview is valid for 120 seconds and one use. |
| `export` | `rust/crates/br-core/src/ipc/command_processor/reading.rs`, `export` | Window only. Export as ZIP. |
| `logs-export` | `rust/crates/br-core/src/ipc/command_processor.rs`, `logs-export` | Window only. Export of the logs. |
| `chat` | `rust/crates/br-core/src/ipc/command_processor.rs`, `chat` | Window only. Chats and their approvals. |
| `models` | `rust/crates/br-core/src/ipc/command_processor.rs`, `models` | Window only. List, download, remove, and since 0.8.0 cancel. |
| `embed-words` | `rust/crates/br-core/src/ipc/command_processor.rs`, `embed-words` | New in 0.8.0. Window only. Vector of typed words for the search in Settings and the user guide. Not logged. |
| `update` | `rust/crates/br-core/src/ipc/command_processor.rs`, `update` | Window only. Check, download and install updates. |
| `os-integrity` | `rust/crates/br-core/src/ipc/command_processor.rs`, `os-integrity` | Window only. OS Integrity state and ignore list. |
| `mcp-approvals` | `rust/crates/br-core/src/ipc/command_processor.rs`, `mcp-approvals` | Window only. Lasting approvals of AI clients and, since 0.8.0, those for 15 minutes. |
| `bypass` | `rust/crates/br-core/src/ipc/command_processor.rs`, `bypass` | New in 0.8.0. Window only. Bypass permissions, from 5 minutes to 24 hours or until turned off. |
| `read-access` | `rust/crates/br-core/src/ipc/command_processor.rs`, `read-access` | New in 0.8.0. Window only. Programs that may read. |
| `program-ask` | `rust/crates/br-core/src/ipc/command_processor.rs`, `program-ask` | New in 0.8.0. Window only. The offer for a program that asks often. |
| `backup` | `rust/crates/br-core/src/ipc/command_processor.rs`, `backup` | New in 0.8.0. Window only. All functions of backup and restore. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| Fluent MCP approval dialog | `rust/crates/br-ui/src/approval_prompt.rs`, `run` | A separate window for the question. Since 0.8.0 "Always allow" asks for Windows Hello or the password. |
| Program asks often window | `rust/crates/br-ui/src/program_ask.rs`, `run_live` | New in 0.8.0. Block, allow for 5 minutes or close. |
| Localhost API client | `rust/crates/br-ui/src/agent/client.rs`, `WireAgentApi::local_api_state` | State of the HTTP server and a new token. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Localhost API card | `rust/crates/br-ui/src/views/settings/outside.rs`, `SettingsShellView::render_local_api_card` | Turn on, port and token of the HTTP server. |
| MCP setup page | `rust/crates/br-ui/src/views/mcp.rs`, `McpView::new` | Main switch, AI programs found on the PC with Connect, Update and Remove, three permission groups, allowed programs and details. In mock mode it never touches the settings of real programs. |
| MCP tools & approvals panel | `rust/crates/br-ui/src/views/mcp.rs`, `McpView::settings_panel` | Tool switches and approvals. |
| Bypass permissions page part | `rust/crates/br-ui/src/views/bypass.rs`, `BypassView::new` | New in 0.8.0. Bypass permissions: a master switch, six single ones and a time. A red banner stays on every page. |
| Programs that may read | `rust/crates/br-ui/src/views/program_access.rs`, `ProgramAccessView::new` | New in 0.8.0. Lists of programs that may read, wait or are blocked. |

### Command line

| Feature | Code entry point | Notes |
|---|---|---|
| CLI entry & routing | `rust/crates/br-cli/src/main.rs`, `main` | `--version`, `os-check`, `mcp`, `ipc` and, since 0.8.0, `wiki`. |
| CLI IPC runner & stream | `rust/crates/br-cli/src/lib.rs`, `run_cli` | One command on the public pipe. Exit code 3 means that scripts are off. Since 0.8.0 it waits up to 60 seconds for the approval to read. |
| MCP client setup CLI | `rust/crates/br-cli/src/lib.rs`, `run_mcp_cli` | `betterrecall mcp clients`, `add`, `remove` and `snippet`. |
| User guide on command line | `rust/crates/br-cli/src/wiki.rs`, `run_wiki_cli` | New in 0.8.0. `betterrecall wiki [page [section]]` prints the user guide as plain text. |

### Delete from the command line

| Feature | Code entry point | Notes |
|---|---|---|
| One-connection purge flow | `rust/crates/br-core/src/ipc/cli_purge.rs`, `CliPurge::run` | `ipc purge` with a preview and a question. `--yes` skips the question. |

### MCP server and relay

| Feature | Code entry point | Notes |
|---|---|---|
| MCP binary role selector | `rust/crates/br-mcp/src/lib.rs`, `is_server_role` | The same program is the server in the install folder and the relay in the data folder. |
| MCP stdio JSON-RPC host | `rust/crates/br-mcp/src/host.rs`, `McpHost::run` | JSON-RPC over standard input and output. Since 0.8.0 three reads run side by side and changes run one after the other. |
| MCP tool router & paging | `rust/crates/br-mcp/src/server.rs`, `McpServer::handle` | Supports the old and new versions of MCP, structured results and pages. |
| Upgrade-resilient relay | `rust/crates/br-mcp/src/relay.rs`, `run_relay` | Starts the installed server again after an update and repeats open requests, so AI programs need no restart. |
| Relay self-check | `rust/crates/br-mcp/src/relay.rs`, `verify_relay_copy` | The relay checks itself against the signed file list. |

### MCP tools

| Feature | Code entry point | Notes |
|---|---|---|
| MCP tools | `rust/crates/br-contracts/src/mcp_tools.rs`, `mcp_tool` | 27 tools (0.7.1: 26), 10 on by default. See the tool table on this page. |

### User guide

| Feature | Code entry point | Notes |
|---|---|---|
| AI page text | `rust/crates/br-wiki/src/ai.rs`, `answer` | New in 0.8.0. Short pages for AI clients, with a list of contents and search. |

### Settings files of AI clients

| Feature | Code entry point | Notes |
|---|---|---|
| MCP client config manager | `rust/crates/br-mcp-clients/src/lib.rs`, `add` | Changes the settings files of 8 AI programs and prints text for 5 more. Keeps a copy before the first change. |
| MCP JSONC config editor | `rust/crates/br-mcp-clients/src/jsonc.rs`, `add_json` | Changes only the BetterRecall entry. Comments and format stay. |
| MCP TOML config editor | `rust/crates/br-mcp-clients/src/toml_cfg.rs`, `add_toml` | The same for TOML files. |
| MCP relay target validator | `rust/crates/br-mcp-clients/src/target.rs`, `McpTarget::check_relay` | Writes nothing if the relay or the install folder is missing. |

## Settings

See `ipc.*`, `mcp.*`, `security.bypass` and `integrations.localApi` in [settings](settings.md).

## Known limits

- The checks identify honest programs. Malware with the rights of the user can imitate a program that the user approved.
- An AI client may send what it reads to its own provider. BetterRecall cannot see or stop that. For this reason MCP and scripts end the no-network guarantee in the app.
- `status` does not need an approval. It contains counts, names of programs that use the graphics card and warnings, but no captured text.
