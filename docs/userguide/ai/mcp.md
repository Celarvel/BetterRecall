---
about: connecting AI apps, tools, approvals
full: 61921390c928
---
AI apps read history through tools. Cloud assistant sends what it reads to its provider: no-network guarantee off while on.

## Connect an app
1. Page "AI assistants (MCP)" > "Let AI assistants search your history" (`mcp.enabled`, default off; also in Settings > Privacy & Security > IPC and MCP).
2. "Your assistants": found apps. Known: Claude Desktop, Claude Code, Cursor, VS Code, Windsurf, Gemini CLI, Codex CLI and others.
3. Connect writes the entry into that app's settings; some apps: copy and paste. Remove takes it out. "Needs an update": old path, select Update. "Others": config to copy.

## Tools
Group switches on the page: "Read text", "See screenshots", "Change things". Switch per tool: "All tools" (`mcp.tools`, default as here). Lite: no replays in "Change things".
- On: reading text (search, one capture, apps and times, transcripts, replay list; private details hidden), status, `lock`, `wiki`.
- Off: screenshots, actions (save replay, pause), `change_settings`, Recall Gate rules.
- `wiki`: this guide. Never asks, nothing of the user in it, works while locked.
- `change_settings`: asks every time, shows change. Can: capture rate and sharpness, replay, look, longer retention, redaction on, sound recording off. Cannot: opposite direction, lock, excluded apps, AI, program access.

## Approvals
- Reading: 15 minutes or always.
- Screenshots: once or 15 minutes.
- Saving replay: once; always if program identifiable.
- Pause, settings, rule changes: every time.

"Allowed and blocked programs" lists approvals, ends them. Lock and panic key end open requests.

## Larger images
`mcp.fullImages` "Larger images for AI apps": default off. Stored screenshot up to 2048 px instead of smaller one. Redaction stays.
