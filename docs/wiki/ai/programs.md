---
about: scripts, IPC, permissions, limits, command line
full: 0a18bda368eb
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
- `ipc.allowClients` "Allowed programs": only these connect. Default empty: any of yours. Reading still asks.
- `ipc.allowControl` "Allow control": pause, resume, save replay, free graphics card. Default off.
- `ipc.allowPurge` "Allow deleting": default off, needs "Allow control".
- `ipc.allowThumbnails` "Allow previews": pictures up to 1280 px wide. Default off.
- `ipc.maxPauseS` "Longest pause (seconds)": default 86400, 60 to 604800.
- `ipc.workWhileLocked` "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself": default on. Lock and panic key stop programs in any case.

## Limits
- `ipc.maxResults` "Maximum results": default 50, 1 to 200.
- `ipc.defaultResults` "Default results": default 10, 1 to 200.
- `ipc.maxResponseBytes` "Maximum response size (bytes)": default 262144, 4096 to 1048576.
- `ipc.maxSearchPerMinute` "Searches per minute": per connection, default 60, 1 to 600.
- `ipc.idleTimeoutS` "Idle timeout (seconds)": default 300, 10 to 3600.
- `ipc.pipeName` "Pipe name": default `BetterRecall`; Windows user ID is added.

## The command line
Not on PATH. PowerShell:
```powershell
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" ipc status
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" ipc help
```
`ipc help`: commands your settings allow. Others: `mcp clients`, `mcp add`, `mcp remove`, `mcp snippet`, `os-check`, `wiki`, `--version`.
