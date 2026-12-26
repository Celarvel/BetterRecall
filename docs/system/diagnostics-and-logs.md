# Diagnostics and logs

This page describes the logs, the audit log and the functions that help to find a fault.

## What it does

Logs stay on the PC and contain no captured text, titles or images. The user can export them as one file and attach it to a report. The audit log shows which program read what and when. BetterRecall sends no reports by itself.

## How it works

| File | Content | Kept |
|---|---|---|
| `logs\agent-YYYYMMDD.log` | Agent, database and pipes | 3 days, 50 MiB for all logs |
| `logs\worker-YYYYMMDD.log` | Models and devices | Same |
| `logs\setup.log` | Setup | Same |
| `logs\integrity.log` | Failed file checks | Not deleted by the clean-up. A new file starts at 2 MiB |
| `logs\privacy.log` | Changed and restored protections. Each line contains the hash of the line before | Not deleted by the clean-up |
| Audit log | Reads, unlocks, deletes, AI requests. Part of the encrypted database | With the database |

`log.level` is `error` by default. For a report, set it to `debug`, repeat the fault and export the logs.

**Regular lines.** Every 10 minutes the agent writes how much memory each part uses, why captures were dropped, how far indexing is behind and which threads are busy.

**Crashes.** A crash writes one line with the thread and the place in the code. Text in quotes is removed, because it could be content. `Scripts/symbolize_crash.py` turns the addresses of a release into names, if the symbols of that build are at hand.

**Status.** `betterrecall ipc status` prints the state as JSON, with all warnings and fallbacks.

## Features

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Diagnostics & memory logger | `rust/crates/br-agent/src/host/diag_log.rs`, `ResourceMonitor::check` | Lines about the system and the settings at start, then warnings about processor, memory and graphics use. |
| Diagnostics snapshot | `rust/crates/br-agent/src/host/diagnostics.rs`, `Diagnostics::report` | Thread times and counters of captures, images, replays and drops. |
| Index backlog log line | `rust/crates/br-agent/src/host/agent_host.rs`, `index_backlog_log_line` | Every 10 minutes: how far indexing is behind and why screens were kept. |
| Agent thread CPU log line | `rust/crates/br-agent/src/native.rs`, `thread_cpu_log_line` | Every 10 minutes: the 10 busiest threads of the agent. |

### Worker process

| Feature | Code entry point | Notes |
|---|---|---|
| Models-in-use log line | `rust/crates/br-worker/src/engine/real.rs`, `RealEngine::models_line_step` | One line about the loaded models every 10 minutes in development builds, every hour in releases. |

### Core and database

| Feature | Code entry point | Notes |
|---|---|---|
| Diagnostic logs archive | `rust/crates/br-core/src/log_export.rs`, `write_bundle` | Packs the logs of all parts, at most 50 MiB, without captured content. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Crash log lines | `rust/crates/br-contracts/src/panic_report.rs`, `install` | One log line per crash with the place in the code. Text in quotes is removed. |
| Process & GPU memory sampler | `rust/crates/br-contracts/src/usage.rs`, `sample_memory` | Memory per process and per graphics card. |
| Log rotation & pruning | `rust/crates/br-contracts/src/logfiles.rs`, `prune_log_dir` | Logs are kept for 3 days and at most 50 MiB in all. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| UI frame stats | `rust/crates/br-ui/src/views/frame_stats.rs`, `tick` | `--stats`: times per picture of the window every 10 seconds. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Audit log view | `rust/crates/br-ui/src/views/audit.rs`, `AuditView::new` | Who read what and when: pipes, unlocks, cloud AI, deletes. |
| Diagnostics & Export logs | `rust/crates/br-ui/src/views/diagnostics.rs`, `DiagnosticsView::new` | System details and the log export, also when the agent does not run. |

## Settings

See `log.level` in [settings](settings.md).

## Known limits

- With the level `error` the log has little about the time before a fault.
- Names of programs and devices can appear in logs. Look at the file before you share it.
