---
about: HTTP endpoints, token, limits
full: 29a3c66cd89a
---
HTTP on `127.0.0.1` for tools without named pipes. Default off. Needs Recall Gate on. No-network guarantee off.

## Turn it on
1. Settings > Privacy & Security > Recall Gate: `gate.enabled`.
2. Settings > Privacy & Security > Integrations: `integrations.localApi`. Windows Hello or password. Off closes all connections.
3. "Create token": starts with `brla_`, shown once, stored as SHA-256 hash. "New token" replaces it at once.
4. `integrations.localApiPort`: 0 = free port at first start.

## Security rules
- Every call: `Authorization: Bearer <token>`, else 401.
- `Origin` header: 403. No CORS. `Host` must be `127.0.0.1` or `localhost`.
- Same checks as public pipe: user, session, medium integrity, no AppContainer, `ipc.allowClients`. Independent of `ipc.enabled`.
- `/gate/*`, `/hook/*`: also `gate.allowOutsideTrigger` and program in `gate.outsideClients`; unknown caller: refused, question shown.
- Lock: `/status`, `/search` follow `ipc.workWhileLocked` after automatic lock, blocked after manual lock. Rules follow `while_locked`.
- Limits: 120 requests per minute; 10 bad tokens in 60 seconds: 429 for 60 seconds; 16 connections; 4 event streams; body 64 KB; rule payload 60 KB, depth 16.
- Audit log: `pipe = "http"`, no bodies, tokens, search words.
- Images: only through rules with screenshot step.

## Endpoints
| Method, path | Does |
|---|---|
| GET `/status` | status JSON |
| GET `/search?q=<text>&limit=<n>` | simple search |
| POST `/search` | `q`, `limit`, `offset`, `from`, `to`, `app`, `kind`, `mode`, `site` |
| GET `/gate/status`, `/gate/list` | rule states, no rule text |
| GET `/gate/history/<rule>` | run times, result classes |
| POST `/gate/run/<rule>` | JSON body = `payload`; rule needs `outside = true` |
| POST `/gate/emit/<name>` | outside message, JSON optional |
| POST `/hook/<name>` | same, JSON or plain text |
| GET `/gate/subscribe` | Server-Sent Events, keepalive 15 s |

`<rule>` percent-encoded: `/gate/run/Lamp%201`. `<name>`: ASCII letters, digits, `_`, `.`, `-`, up to 64, no `..`.

## Script example (PowerShell)
```powershell
$headers = @{ Authorization = "Bearer $env:BR_TOKEN" }
Invoke-RestMethod -Uri "http://127.0.0.1:23456/status" -Headers $headers
Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:23456/gate/run/notify-desk" -Headers $headers -ContentType "application/json" -Body '{"room":"office"}'
```
