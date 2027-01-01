---
about: scripts, IPC, permissions, limits, command line
full: fd7acc3fc29f
---
Settings > Privacy & Security > IPC and MCP. No-network guarantee off while either is on.
- `ipc.enabled` "Allow scripts (IPC)": default off. command line, programs under your account.
- `mcp.enabled` "Allow AI assistants (MCP)": default off. page mcp.

## A program asks to read
First read: question in BetterRecall window. Deny, allow 15 minutes, always allow (needs Windows Hello or unlock password).
- Never "always": scripts started through cmd, bun, deno, uv, "python -m". Changed script asks again.
- Three questions in a row denied or unanswered: no questions about new programs for 10 minutes.
- `ipc.readClients` "Programs that may read your history": default empty, end approvals there. `ipc.readBlocked`: blocked programs, default empty. A deceiving program can pass as an allowed one.

## What programs may do
- `ipc.allowClients` "Programs that may connect": only these connect. Default empty: any of yours. Reading still asks.
- `ipc.allowControl` "Allow control": pause, resume, save replay, free graphics card. Default off.
- `ipc.allowPurge` "Allow deleting": default off, needs "Allow control".
- `ipc.allowThumbnails` "Allow scripts to get screenshots": pictures up to 1280 px wide. Default off.
- `ipc.maxPauseS` "Longest pause by a script (hours)": default 24, 0.1 to 168. Stored in seconds: 86400.
- `ipc.workWhileLocked` "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself": default on. Lock and panic key stop programs in any case.

## Limits
- `ipc.maxResults` "Most results per search": default 50, 1 to 200.
- `ipc.defaultResults` "Results per search": default 10, 1 to 200.
- `ipc.maxResponseBytes` "Maximum response size (bytes)": default 262144, 4096 to 1048576.
- `ipc.maxSearchPerMinute` "Searches per minute": per connection, default 60, 1 to 600.
- `ipc.idleTimeoutS` "Idle timeout (seconds)": default 300, 10 to 3600.
- `ipc.pipeName` "Connection name (pipe)": default `BetterRecall`; Windows user ID is added.

## The command line
Not on PATH. PowerShell:
```powershell
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" ipc status
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" ipc help
```
`ipc help`: commands your settings allow. Others: `mcp clients`, `mcp add`, `mcp remove`, `mcp snippet`, `os-check`, `wiki`, `--version`.
