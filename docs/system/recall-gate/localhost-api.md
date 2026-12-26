# Localhost API

The localhost API lets scripts and tools that cannot use Windows named pipes talk to BetterRecall over HTTP on `127.0.0.1`. It is off by default and requires Recall Gate to be on.

## Turn it on

1. Open **Settings > Privacy & Security > Recall Gate** and turn on **Recall Gate** (`gate.enabled`).
2. Open **Settings > Privacy & Security > Integrations** and turn on **Localhost API** (`integrations.localApi`).
   - Turning it on shows a warning explaining what opens up and asks for Windows Hello or your password.
   - Turning it off (or turning Recall Gate off) needs nothing and closes every open connection at once, including open event streams.
3. Under **Localhost API token**, click **Create token**.
   - The token starts with `brla_` and is shown **once**. BetterRecall stores only its SHA-256 hash inside a DPAPI-protected file (`keys\localapi-token.bin`).
   - Clicking **New token** replaces the old token immediately and closes open event streams.
4. Set **Localhost API port** (`integrations.localApiPort`), or leave it at `0` to pick a free port automatically on first start.

The localhost API listens on `127.0.0.1` only. BetterRecall cannot see what a local program does with data it reads, so turning the localhost API on shows the "No-network guarantee off" banner (dismissible for 30 days, and shown again early if another reason changes).

## Security rules

- **Bearer token required:** every call must send `Authorization: Bearer <token>`. Without a valid token, calls return `401 Unauthorized`.
- **No browser or DNS-rebinding access:** any request with an `Origin` header is refused (`403 Forbidden`), and no CORS headers are sent. The `Host` header must be `127.0.0.1` or `localhost` (matching the listening port when a port is given).
- **Same peer checks as the public pipe:** BetterRecall resolves the connecting TCP socket's owning process and enforces the same user SID, session, medium integrity, no AppContainer, and `ipc.allowClients` checks as the public pipe.
- **Recall Gate allow-list:** every `/gate/*` and `/hook/*` call also checks `gate.enabled`, `gate.allowOutsideTrigger`, and the pinned `gate.outsideClients` allow-list. Unknown callers are refused and trigger the same Allow prompt as the public pipe.
- **Independent of the public pipe switch:** the localhost API is controlled by its own switch (`integrations.localApi`) and token auth; it does **not** depend on `ipc.enabled` ("Allow scripts (IPC)").
- **Lock rules:** locked-store rules match the public pipe. `GET /status` and `GET`/`POST /search` follow `ipc.workWhileLocked` while auto-locked and are blocked after user Lock. Recall Gate runs follow each rule's `while_locked` setting; `/gate/status`, `/gate/list`, and `/gate/history` answer pinned callers while locked.
- **Limits:** 120 requests per minute; 10 bad-token attempts in 60 seconds return `429` for bad or missing tokens for 60 seconds (valid tokens and Origin/Host refusals are not affected by the lockout). At most 16 concurrent connections and 4 concurrent SSE streams. Request body cap is 64 KB (Recall Gate JSON payloads are capped at 60 KB and depth 16).
- **Audit:** connects, refusals, and calls (including `/status`, locked/error refusals, and stream refusals) are logged in the audit log with `pipe = "http"`. Request bodies, tokens, and search query text are never logged. Origin/Host/rate refusals are throttled to avoid log floods.
- **Screenshots:** images can only leave through Recall Gate rules using the screenshot step with its confirmation dialog (when enabled).

## Endpoints

| Method | Path | Public pipe equivalent | Notes |
|---|---|---|---|
| `GET` | `/status` | `status` | Returns agent status JSON. |
| `GET` | `/search?q=<text>&limit=<n>` | `search` | Simple search; `limit` is optional. |
| `POST` | `/search` | `search` | Full JSON search object (`q`, `limit`, `offset`, `from`, `to`, `app`, `kind`, `mode`, `site`). |
| `GET` | `/gate/status` | `gate status` | Rule states and running count; never returns rule text. |
| `GET` | `/gate/list` | `gate list` | Rule names, enabled, `whileLocked`, last run time and result class. |
| `GET` | `/gate/history/<rule>` | `gate history <rule>` | Recent run times and result classes. |
| `POST` | `/gate/run/<rule>` | `gate run <rule> [json]` | Optional JSON body passed as `payload`. Rule needs `outside = true`. |
| `POST` | `/gate/emit/<name>` | `gate emit <name> [json]` | Sends an outside message with optional JSON body. Shared with the public pipe `gate emit` verb. |
| `POST` | `/hook/<name>` | `gate emit <name> [json]` | Incoming webhook; accepts JSON or plain UTF-8 text (empty body allowed). Fires `message` triggers with `from = "outside"`. |
| `GET` | `/gate/subscribe` | `gate subscribe` | Server-Sent Events (`text/event-stream`). Sends `data: {"ok":true,"data":{"subscribed":"gate"}}\n\n` first, then `data: <json>\n\n` event lines and `: keepalive\n\n` every 15 s. Closes on client disconnect, Recall Gate or outside triggers turning off, caller being blocked or unpinned, API turning off, or token replacement. |

`<rule>` is any rule name, percent-encoded: `/gate/run/Lamp%201`. `<name>` uses ASCII letters, digits, `_`, `.`, and `-` (up to 64 characters; `..` is refused).

Note: `POST /gate/emit/<name>`, `POST /hook/<name>`, and `GET /gate/subscribe` forward straight to the public pipe command processor so both transports share the same rules, audit, and allow-list logic.

## Script example (PowerShell)

Save your token in an environment variable (`$env:BR_TOKEN`) instead of hard-coding it in a script.

```powershell
$port = 23456
$base = "http://127.0.0.1:$port"
$headers = @{ Authorization = "Bearer $env:BR_TOKEN" }

# 1. Check status
$status = Invoke-RestMethod -Uri "$base/status" -Headers $headers
Write-Host "Capturing:" $status.data.capturing

# 2. Trigger a rule with outside = true
$body = @{ room = "office"; source = "script" } | ConvertTo-Json -Compress
Invoke-RestMethod -Method Post -Uri "$base/gate/run/notify-desk" `
    -Headers $headers -ContentType "application/json" -Body $body

# 3. Send an incoming webhook
Invoke-RestMethod -Method Post -Uri "$base/hook/build-finished" `
    -Headers $headers -ContentType "application/json" `
    -Body '{"project":"app","ok":true}'
```

## Script example (Python)

```python
import json
import os
import urllib.request

PORT = 23456
BASE = f"http://127.0.0.1:{PORT}"
HEADERS = {
    "Authorization": f"Bearer {os.environ['BR_TOKEN']}",
    "Content-Type": "application/json",
}

def call(method, path, payload=None):
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    req = urllib.request.Request(BASE + path, data=data, headers=HEADERS, method=method)
    with urllib.request.urlopen(req, timeout=10) as resp:
        return json.loads(resp.read().decode("utf-8"))

print("Status:", call("GET", "/status"))
print("Rules:", call("GET", "/gate/list"))
print("Run:", call("POST", "/gate/run/notify-desk", {"note": "from python"}))

# Stream Recall Gate events (Server-Sent Events)
req = urllib.request.Request(BASE + "/gate/subscribe", headers={"Authorization": HEADERS["Authorization"]})
with urllib.request.urlopen(req, timeout=60) as resp:
    for raw in resp:
        line = raw.decode("utf-8").strip()
        if line.startswith("data: "):
            print("Event:", json.loads(line[6:]))
```
