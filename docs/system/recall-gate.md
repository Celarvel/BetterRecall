# Recall Gate

Recall Gate runs rules that the user writes: when something happens, do something.

The help for writing rules is part of the app: [code](recall-gate/code.md), [visual editor](recall-gate/visual.md) and [localhost API](recall-gate/localhost-api.md). This page describes how the engine works.

## What it does

A rule has a trigger, conditions and steps. Triggers are for example a new capture with certain words, an app that comes to the front, a time, a lock or a message. Steps can notify, write files, run a script or program, send a web request or control BetterRecall. Rules are off until the user turns on Recall Gate. Dangerous rules need Windows Hello or the password. Rules came with 0.6.0. The visual editor came with 0.6.1. Messages from outside, screenshots, webhooks and Home Assistant are new in 0.7.0.

## How it works

**Rules file.** `gate\rules.toml` in the data folder. The agent keeps a signed copy in the database. If another program changes the file, the last good version comes back and the changed file is moved to `gate\rejected`.

**Saving.** A file must be valid, must pass the protection scan and must not have been changed elsewhere. If a rule gets a new powerful action, the user reviews a list of what it may do and confirms with Windows Hello or the password. An identity check of the last 60 seconds replaces the second part only: since 0.8.0 the list is always shown once for exactly that change (`CommandProcessor::reviewed_gate`).

**Engine.** One thread schedules, a few run the steps. Limits:

| Limit | Value |
|---|---|
| Rules | 200 |
| Steps per rule | 100 |
| Steps per run | 10,000 |
| Runs at the same time | 32 |
| Actions per minute, all rules together | 60 unless the file sets another value |
| Time for a step | 60 seconds, at most 1 hour |
| Script or program | 1 GB of memory, 16 processes |
| Stored runs per rule | 50 |

**Data from outside.** Everything that comes from other programs, web answers, files or captured text is marked. Marked data may be passed to a script as an argument, but it may not choose the file, the host, the program or the command.

**Protection of the PC.** With `gate.protectSystem`, scripts and programs run with low rights and are scanned for changes to the registry, device settings and BetterRecall itself.

**While locked.** Rules follow `ipc.workWhileLocked` unless the rule sets `while_locked`. After a lock by the user or a panic no rule runs. A panic drops waiting runs that hold captured data.

**Other programs** may start only rules with `outside = true`. A new program is asked about first. AI clients can read and change rules through MCP, see [MCP, scripts and the command line](mcp-ipc-cli.md).

**Screenshots of rules** go through the same checks as captures and are shown to the user before they leave, unless `gate.screenshotsOutConfirm` is off.

## Features

### Window checks and redaction

| Feature | Code entry point | Notes |
|---|---|---|
| Gate screenshot grab | `rust/crates/br-agent/src/host/capture_app.rs`, `capture_app_max` | Takes the picture of an app window or a screen (1 to 16) for a screenshot step. |
| Gate monitor shot masking | `rust/crates/br-agent/src/host/capture_app.rs`, `capture_monitor` | On a picture of a whole screen, BetterRecall windows, excluded programs and private browser windows are black. Windows are checked before and after the picture is taken. |
| Regex entity kinds | `rust/crates/br-agent/src/privacy/redactor.rs`, `Redactor::regex_entity_kinds` | Mail addresses, phone and card numbers can start a rule without the name model. |

### Rule engine

| Feature | Code entry point | Notes |
|---|---|---|
| Rules parser | `rust/crates/br-agent/src/host/gate/model.rs`, `RuleSet::parse` | Reads the rules (TOML) and reports errors with line and column. |
| Summary of powerful actions | `rust/crates/br-agent/src/host/gate/model.rs`, `RuleSet::powerful_summary` | Lists what a powerful rule may do, in full, before the user confirms it. Hidden characters are made visible. |
| Engine | `rust/crates/br-agent/src/host/gate/engine.rs`, `GateEngine::start` | One scheduler thread and separate worker threads. At most 10,000 steps per run and 8 messages in a chain. |
| PowerShell step | `rust/crates/br-agent/src/host/gate/actions.rs`, `run_powershell` | Runs a script file. Values are passed as arguments only. Time limit 60 seconds, at most 1 hour. At most 1 GB of memory and 16 processes. |
| Program step | `rust/crates/br-agent/src/host/gate/actions.rs`, `run_program_outbound` | Starts a program by its full path. Batch files are refused. Can pass input and read up to 60 KB of output. |
| HTTP step | `rust/crates/br-agent/src/host/gate/actions.rs`, `run_http` | HTTP requests to this PC or to hosts in `gate.allowHosts`. Hosts outside the PC also need `integrations.http`. Internet hosts need HTTPS. |
| App_open/app_exit triggers | `rust/crates/br-agent/src/host/gate/proc_watch.rs`, `ProcWatch::tick` | Starts a rule when a program starts or ends. Checked every 2 seconds, only while such a rule exists. |
| Model trigger | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::model_tick` | Starts a rule when a model fails, works again or marks a screen. |
| Capture text_matches | `rust/crates/br-agent/src/host/gate/model.rs`, `compile_text_regex` | Search pattern on the redacted text, at most 256 characters, with a method that cannot run forever. |
| Pipe step | `rust/crates/br-agent/src/host/gate/pipe_action.rs`, `run_pipe` | Sends up to 60 KB to a named pipe of another program and reads the reply. BetterRecall's own pipes are refused. |
| Runtime | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::start` | Connects the engine with the agent: start, lock, capture events, idle time. With the explicit-image filter on, rules that use screen text wait for the check. |
| On/off | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::set_enabled` | `gate.enabled`, off by default. While off, rules can be read and edited but do not run. |
| Recall Gate IPC bridge | `rust/crates/br-agent/src/host/gate_host.rs`, `Bridge` | The BetterRecall commands that a rule may use. Since 0.8.0 the user's own rules do not need `ipc.allowControl`. |
| Refused commands | `rust/crates/br-agent/src/host/gate/model.rs`, `refused_verb` | New in 0.8.0. The commands `thumb` and `timeline` are refused in rules. |
| Recall Gate AI change check | `rust/crates/br-agent/src/host/gate/mcp_change.rs`, `check` | New in 0.8.0. An AI client may not move or read hidden values and may not add steps that need the user in the editor. |
| File watch | `rust/crates/br-agent/src/host/gate_host.rs`, `DirWatcher` | If another program changes the rules file, the last good version comes back and the user is told. |
| Calls | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::call` | All rule commands go through one function: lock check, size limit 1 MiB, and identity check for powerful rules. |
| Single-rule calls | `rust/crates/br-agent/src/host/gate_host.rs`, `replace_rule` | Reads, changes or deletes exactly one rule. A dry run shows the difference first. |
| Rule canon | `rust/crates/br-agent/src/host/gate_host.rs`, `rule_canon` | Compares two rules by meaning, not by the order of keys. |
| Per-rule while locked | `rust/crates/br-agent/src/host/gate/engine.rs`, `Scheduler::held` | `while_locked` per rule. Without it the rule follows `ipc.workWhileLocked`. Held runs go on after the unlock. |
| Disabled rules + kept queues | `rust/crates/br-agent/src/host/gate/engine.rs`, `Scheduler::drain_rule_queue` | A disabled rule drops its queue. Rules that stay enabled keep theirs when the file is loaded again. |
| Protection scan | `rust/crates/br-agent/src/host/gate/protect.rs`, `ProtectScan::powershell_text` | `gate.protectSystem`: scans PowerShell, program and write steps for the registry, device settings, BetterRecall files and hidden commands. A hit stops the step. |
| Protection on save | `rust/crates/br-agent/src/host/gate/model.rs`, `RuleSet::protect_violations` | The same scan refuses the whole file when it is saved. |
| Low-integrity run | `rust/crates/br-agent/src/host/gate/actions.rs`, `low_integrity_token` | With `gate.protectSystem` on, scripts and programs run with low rights (low integrity). |
| Processed-data signals | `rust/crates/br-agent/src/host/gate_signals.rs`, `push` | A small queue in memory passes events of the recording to the engine. A panic or a delete clears it. |
| Signal drain | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::signal_tick` | Turns the queue into rule events once per tick. |
| Transcript/blocked/dropped/entity triggers | `rust/crates/br-agent/src/host/gate/model.rs`, `RuleSet::wanted_signals` | Triggers for new speech text, blocked screens, dropped screens and private data types. |
| Recall Gate NSFW flagged signal | `rust/crates/br-agent/src/host/gate_signals.rs`, `nsfw_flagged` | Tells rules that the explicit-image filter blocked a screen. |
| Outside opt-in | `rust/crates/br-agent/src/host/gate/model.rs`, `RuleDef.outside` | Other programs may start a rule only with the rule key `outside`, AI clients without a question only with `mcp`. Turning them on needs an identity check. |
| Webhook step | `rust/crates/br-agent/src/host/gate/integrations.rs`, `run_webhook` | `integrations.webhooks`: sends up to 60 KB to an allowed host, signed with a secret if there is one. Two more tries. Since 0.8.0 an answer of HTTP 400 or higher is an error in the steps of the run. |
| Home_assistant step | `rust/crates/br-agent/src/host/gate/integrations.rs`, `run_home_assistant` | `integrations.homeAssistant` and `integrations.homeAssistantUrl`: calls a service of Home Assistant with a stored token. Errors as for webhooks. |
| Live integration switches | `rust/crates/br-agent/src/host/gate/integrations.rs`, `IntegrationSwitches` | Turning an integration off stops its running requests at once. |
| Integration failure alert | `rust/crates/br-agent/src/host/gate/integrations.rs`, `note_delivery` | Three failures in a row raise an alert. |
| Https rule | `rust/crates/br-agent/src/host/gate/actions.rs`, `check_https_rule` | Private networks may use HTTP. Internet hosts need HTTPS. |
| Wait notices | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::wait_check` | Tells the user once that rules wait for the passphrase or the first unlock. |
| Outside messages | `rust/crates/br-agent/src/host/gate/engine.rs`, `GateEngine::emit_outside` | Messages from programs and AI clients reach only rules that listen for them. Their number is limited. |
| Taint guard | `rust/crates/br-agent/src/host/gate/engine/steps.rs`, `Scheduler::taint_refusal` | Data from outside may not choose the file, host, program or script of a step. |
| Shell program guard | `rust/crates/br-agent/src/host/gate/engine.rs`, `Scheduler` | Command shells are refused when their arguments contain data from outside. |
| Taint persistence | `rust/crates/br-agent/src/host/gate/engine.rs`, `format_persisted_vars` | The mark "from outside" is saved with the variables. Panic and deletes clear the variables. |
| Public events | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::set_public_sink` | Other programs can follow starts and ends of rules, without captured text. |
| Held runs drop | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::on_panic` | Panic drops all waiting runs with captured data. A delete drops the runs of the deleted captures. |
| Lock at once | `rust/crates/br-agent/src/host/gate/engine.rs`, `OWN_LOCK_GRACE` | A lock stops rules at once. A rule that locks BetterRecall itself gets 1 more second. |
| Power level trigger | `rust/crates/br-agent/src/host/gate/engine/event_data.rs`, `event_matches` | Starts a rule once when the battery falls below a level. |
| Busy outside runs | `rust/crates/br-agent/src/host/gate/engine.rs`, `Scheduler::handle_manual_run` | Runs from outside follow the limit of the rule and get "rule is busy". |
| Rules file mutex | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::check_rules_file` | Saving, the file watch and "Delete everything" exclude each other, so deleted rules do not come back. |
| Direct edit review | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::apply_file` | The saved text must be exactly the text that the user reviewed. |
| File trigger | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::file_tick` | Watches up to 20,000 files of a folder inside `gate.writeFolders` or `gate.watchFolders`, every 2 seconds. |
| Screenshot step | `rust/crates/br-agent/src/host/gate/shots.rs`, `ShotRequest` | Picture of an app, a screen or a stored capture for a rule. Needs `gate.screenshotsOut`. All privacy checks apply. If one fails, no picture is sent. |
| Screenshot confirm | `rust/crates/br-agent/src/host/gate_host.rs`, `ask_shot_prompt` | `gate.screenshotsOutConfirm`: a window shows each picture and waits 60 seconds for an answer. |
| Screenshot outputs | `rust/crates/br-agent/src/host/gate/engine/action_jobs.rs`, `ShotOut` | A picture can go to a file, a host, a pipe or the program that started the rule. At most 12 MB per picture and 12 MB per minute. |
| Run reply wait | `rust/crates/br-agent/src/host/gate/shots.rs`, `ReplyBox::wait` | The program that started a rule can wait for its reply. A cancelled run answers at once. |
| Recall Gate Home Assistant trigger | `rust/crates/br-agent/src/host/gate/ha_watch.rs`, `HaWatch::start` | Starts a rule when a Home Assistant entity changes. Uses one WebSocket connection with growing waits. |
| Recall Gate HA link sync | `rust/crates/br-agent/src/host/gate_host.rs`, `GateRuntime::ha_tick` | The connection exists only while an enabled rule needs it. |
| Integration audit | `rust/crates/br-agent/src/host/gate_host.rs`, `audit_integration` | Every request to another PC gets a row in the audit log. |
| Remote http drop | `rust/crates/br-agent/src/host/gate/engine/steps.rs`, `Scheduler::drop_remote_http` | Requests in progress stop when `integrations.http` is turned off or the host is no longer allowed. |

### Security, keys and callers

| Feature | Code entry point | Notes |
|---|---|---|
| Integration secrets (DPAPI) | `rust/crates/br-core/src/integration_secrets.rs`, `IntegrationSecrets` | Tokens and webhook secrets are encrypted for the Windows account and never shown again. |
| Recall Gate outside callers | `rust/crates/br-core/src/ipc/gate_callers.rs`, `GateCallers::check` | `gate.outsideClients`, `gate.outsideBlocked`: a new program is asked about: allow, once, deny or never. A question ends after 10 minutes, "once" after 2 minutes. |
| Outside caller signer audit | `rust/crates/br-core/src/ipc/gate_callers.rs`, `signer_label` | The audit log names the signer of the program. |

### Shared security rules

| Feature | Code entry point | Notes |
|---|---|---|
| Recall Gate rule names | `rust/crates/br-contracts/src/gate_names.rs`, `gate_rule_name_ok` | Up to 128 bytes without control characters. Hidden characters in names from files are shown as codes. |
| Recall Gate tamper guard | `rust/crates/br-core/src/gate_guard.rs`, `GateGuard::check_at_start` | Signs the rules file. A changed file is moved to `gate\rejected` and the last good one comes back. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Integrations settings | `rust/crates/br-contracts/src/settings.rs`, `IntegrationsSettings` | The `integrations.*` keys, all off by default. |
| Home Assistant URL rule | `rust/crates/br-contracts/src/settings.rs`, `valid_home_assistant_url` | Only a plain HTTP or HTTPS address without a name, password or query. |
| Recall Gate settings | `rust/crates/br-contracts/src/settings.rs`, `GateSettings` | The `gate.*` keys with their limits. |
| Gate.enabled | `rust/crates/br-contracts/src/settings.rs`, `GateSettings.enabled` | Off by default since 0.7.0. Everything around rules needs it. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| Gate screenshot confirm window | `rust/crates/br-ui/src/shot_prompt.rs`, `run` | Shows the picture that a rule wants to send, with the target. |
| Outside callers client | `rust/crates/br-ui/src/agent/client.rs`, `WireAgentApi::gate_callers` | List of programs that asked, and the answers. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Outside caller banners | `rust/crates/br-ui/src/views/shell.rs`, `gate_caller_banner_text` | A banner for each program that waits for an answer. |
| Recall Gate page | `rust/crates/br-ui/src/views/gate_main.rs`, `GateMainView::new` | The page of Recall Gate in the main window. |
| Recall Gate rules view | `rust/crates/br-ui/src/views/gate_page.rs`, `GateView::new` | List of rules, code editor, import, export and the switch "Run while locked". |
| Recall Gate off state | `rust/crates/br-ui/src/views/gate_main.rs`, `GateMainView::off_message` | While off, the page is grey with one button to turn it on. |
| Recall Gate Editor window | `rust/crates/br-ui/src/views/gate_editor/mod.rs`, `open` | Editor window with a visual and a code view, templates, help and undo. |
| Recall Gate flow graph | `rust/crates/br-ui/src/views/gate_editor/graph.rs`, `RuleGraph` | Turns a rule into a graph and back. Comments in the code stay. |
| Recall Gate canvas | `rust/crates/br-ui/src/views/gate_editor/canvas.rs`, `CanvasState` | The drawing area: move, zoom, connect, keyboard control. |
| Recall Gate editor right-click menu | `rust/crates/br-ui/src/views/gate_editor/menu.rs`, `menu_items` | Menu for rules, triggers and steps. |
| Recall Gate editor unlock | `rust/crates/br-ui/src/views/gate_editor/mod.rs`, `GateEditor::unlock` | Unlock inside the editor. |
| Recall Gate editor conflict & kept text | `rust/crates/br-ui/src/views/gate_editor/mod.rs`, `GateEditor::unsaved` | If the rules changed elsewhere: save anyway, reload or cancel. Unsaved text survives a lock in memory. |
| Recall Gate docs table scroll bar | `rust/crates/br-ui/src/views/gate_editor/mod.rs`, `table_scrollbar` | Wide tables in the help can be scrolled. |
| Recall Gate docs search | `rust/crates/br-ui/src/views/gate_editor/docs.rs`, `Doc::sections_with` | New in 0.8.0. Sections with the typed words come first, whole words before parts of words. "What you might want" adds up to 5 sections or table rows that fit the meaning; choosing one opens the docs there. If the shown docs have nothing, places in the other docs are offered. Without the search model only the words are searched. |
| Recall Gate delayed trigger badge | `rust/crates/br-ui/src/views/gate_editor/canvas.rs`, `trigger_delayed` | Marks triggers that come with a delay. |
| Recall Gate integration nodes | `rust/crates/br-ui/src/views/gate_editor/graph.rs`, `ACTION_KINDS` | Editor parts for webhook, Home Assistant, screenshot and reply steps. |
| Recall Gate step templates | `rust/crates/br-ui/src/views/gate_editor/graph.rs`, `StepNode::default_for` | New steps start with valid values. |
| Recall Gate new triggers in editor | `rust/crates/br-ui/src/views/gate_editor/graph.rs`, `TRIGGER_SOURCES` | Editor parts for file, Home Assistant and message triggers. |
| Recall Gate Rule Assist dialog | `rust/crates/br-ui/src/views/gate_editor/rule_assist.rs`, `RuleAssist` | AI Rule Assist: describe, preview, question, review with the difference. |
| Recall Gate props panel | `rust/crates/br-ui/src/views/gate_editor/props.rs`, `FieldKey` | The fields of the selected part. |
| Recall Gate webhook secret prompt | `rust/crates/br-ui/src/views/gate_editor/props.rs`, `GateEditor::render_secret_prompt` | Asks for a missing webhook secret and saves it encrypted. |
| Recall Gate editor save | `rust/crates/br-ui/src/views/gate_page.rs`, `GateView::save_external` | Saves through the agent with the same checks as the page. |
| Recall Gate editor invalid field hold | `rust/crates/br-ui/src/views/gate_editor/mod.rs`, `hold_invalid` | A wrong field must be corrected before saving. |
| Recall Gate save review lines | `rust/crates/br-ui/src/views/gate_page.rs`, `review_lines` | One sentence for each thing a rule may do. |
| Integrations group | `rust/crates/br-ui/src/views/settings.rs`, `HTTP_ENABLE_TEXT` | The page Integrations with a warning before HTTP is turned on. |
| Webhooks + Home Assistant switches | `rust/crates/br-ui/src/views/settings.rs`, `WEBHOOKS_ENABLE_TEXT` | Warnings before webhooks and Home Assistant are turned on. |
| Integration secrets card | `rust/crates/br-ui/src/views/settings/outside.rs`, `SettingsShellView::render_integration_secrets_card` | Set or clear a secret. It is never shown again. |
| Outside access card | `rust/crates/br-ui/src/views/settings/outside.rs`, `SettingsShellView::render_outside_access_card` | Allowed, blocked and waiting programs. |
| Screenshots out settings | `rust/crates/br-ui/src/views/settings_schema.rs`, `ALL_SETTINGS` | Switches for screenshots of rules and for watched folders. |

## Settings

See `gate.*` and `integrations.*` in [settings](settings.md).

## Known limits

- The protection scan finds known patterns. It is a help against mistakes and simple attacks, not a sandbox. Read a rule from someone else before you turn it on.
- An approval for a script program covers the script, but other programs of the user can start the same script.
- Triggers for transcripts, models and text come after the event, because the models need time.
- Rules for transcripts and names never run in Lite.
