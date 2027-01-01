---
title: AI clients (MCP)
group: Privacy and security
order: 280
summary: Let Claude, Cursor and other AI apps search your history.
asks: #connect-an-app how do I let Cursor or VS Code read my history | #approvals the AI app is not allowed to read | #tools stop the AI from seeing my screenshots | can ChatGPT or Claude find things I saw
pages: mcp
settings: mcpTools, mcpClients
keys: mcp.tools, mcp.fullImages
related: programs, bypass, audit-log, ai-features
---
MCP is a way for AI apps to use tools. With it, an AI app can search your history. An assistant that uses a cloud model sends what it reads to its provider. So the no-network guarantee is off while MCP is on.

## Connect an app

1. Turn on "Allow AI assistants (MCP)" in Settings > Privacy & Security > IPC and MCP.
2. Open the MCP page. It lists the apps it knows, among them Claude Desktop, Claude Code, Cursor, VS Code, Windsurf, Gemini CLI and Codex CLI.
3. Select Add. BetterRecall writes its entry to the settings of that app. For some apps you copy the text and paste it yourself.

Nothing is changed in another app until you select Add. Remove takes the entry out again.

## Tools

Each tool has its own switch in "MCP tools and approvals".

- Tools that read text are on: search, one capture, apps and times, transcripts, the list of replays. E-mail addresses, phone numbers, passwords and similar are hidden in the text they get.
- The tool `wiki` is on. It gives the AI app the pages of this user guide, so it can answer questions about BetterRecall. It never asks, because it reads nothing of yours, and it works while your history is locked.
- Tools that send screenshots are off.
- Tools that do something are off, such as saving a replay or pausing capture. The tool that locks your history is on.
- The tool that changes settings is off. It asks every time and shows the change. It can change how often and how sharply the screen is captured, instant replay and the look, and keep captures longer. It can turn redaction on and sound recording off, never the other way round. It can't change the lock, the excluded apps, AI, or access for programs.
- Tools for Recall Gate rules are off. Every change of a rule asks you.

## Approvals

The first time an app reads, BetterRecall asks. You can allow reading for 15 minutes or always, and screenshots once or for 15 minutes. Saving a replay can be allowed once, or always when BetterRecall can identify the program. Pausing capture, changing settings and changing rules ask every time. The page lists all approvals with a way to end them. Lock and the panic key end requests that are open.

## Larger images

**Larger images for AI apps** sends the stored screenshot, up to 2048 pixels, instead of a smaller one. It can show more of the screen. Hidden text stays hidden.
