---
title: Scripts and other programs
group: Privacy and security
order: 270
summary: Let your own scripts read or control BetterRecall, and see who may do so.
asks: #a-program-asks-to-read a window asks if a program may read my history | #a-program-asks-to-read block a program for good | #the-command-line use it from PowerShell | the script can't connect
settings: ipc
keys: ipc.enabled, mcp.enabled, ipc.pipeName, ipc.allowClients, ipc.allowControl, ipc.allowPurge, ipc.maxPauseS, ipc.allowThumbnails, ipc.workWhileLocked, ipc.maxResults, ipc.defaultResults, ipc.maxResponseBytes, ipc.maxSearchPerMinute, ipc.idleTimeoutS, ipc.readClients, ipc.readBlocked
related: mcp, bypass, integrations, audit-log, security
---
Other programs can't reach your history until you turn this on.

- **Allow scripts (IPC)**: opens a connection on this PC for the command line and other programs that run under your account.
- **Allow AI assistants (MCP)**: the same for AI clients. See [AI clients](mcp.md).

BetterRecall can't see what a program does with the text it reads. So the no-network guarantee is off while one of these is on.

## A program asks to read

The first time a program wants to read, BetterRecall asks in its own window. You can deny, allow it for 15 minutes, or always allow it. "Always allow" needs Windows Hello or an unlock password.

Some programs can't always be allowed, because BetterRecall can't tell which code runs in them. This holds for scripts started through cmd, bun, deno, uv or "python -m". A script that changed asks again.

After three questions in a row that you deny or don't answer, BetterRecall does not ask about new programs for 10 minutes.

**Programs that may read your history** lists allowed programs, and below them the blocked ones. You can end an approval there. A program that is written to deceive can pass as one you allowed. Block programs you don't trust.

## What programs may do

- **Programs that may connect**: only these may connect. When the list is empty, any program of yours may connect. It still has to ask before it reads.
- **Allow control**: pause, resume, save a replay, and free the graphics card.
- **Allow deleting**: programs may delete captures. It needs "Allow control".
- **Allow scripts to get screenshots**: programs get pictures up to 1280 pixels wide.
- **Longest pause by a script (hours)** (under Advanced): the longest pause a program can set.
- **Keep scripts, MCP and Recall Gate working while BetterRecall locks itself**: on by default. Lock and the panic key stop programs in any case.

## Limits

- **Results per search** and **Most results per search** (under Advanced): how many captures one search returns when the program names no number, and how many it can ask for.
- **Maximum response size (bytes)**: the size of one answer.
- **Searches per minute**: for all scripts together, and for all AI apps together.
- **Idle timeout (seconds)**: closes a connection that is not used.
- **Connection name (pipe)** (under Advanced): the name of the connection. Your Windows user ID is added to it.

## The command line

The program is not on the search path of Windows. In PowerShell:

```powershell
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" ipc status
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" ipc help
```

`ipc help` lists the commands that your settings allow. Other commands are `mcp clients`, `mcp add`, `mcp remove`, `mcp snippet`, `os-check`, `wiki` and `--version`.
