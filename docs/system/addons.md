# BetterRecall add-ons

An add-on is a separate program that talks to the BetterRecall agent over its public named pipe. It does not run inside BetterRecall and gets nothing the pipe does not offer. All commands are listed in [MCP, scripts and the command line](mcp-ipc-cli.md). The first design of the protocol is in the [research notes](../versions/plan/research/research.md), section 7. This guide covers what an add-on needs to get started.

## Turning it on

The pipe is off by default. In Settings, IPC and MCP:

| Key | Default | What it allows |
|---|---|---|
| `ipc.enabled` | off | The public pipe `\\.\pipe\BetterRecall.<your user SID>` exists |
| `ipc.allowControl` | off | `pause`, `resume`, `gpu yield`, `gpu release`, `replay save` |
| `ipc.allowPurge` | off | `purge` (with `ipc.allowControl`) |
| `ipc.allowThumbnails` | off | `thumb` |
| `ipc.allowClients` | empty | Optional allow-list of client program paths |
| `ipc.workWhileLocked` | on | Data verbs (`search`, `latest`, `get`, `replay list`, `pauses`) go on after BetterRecall locked by timer. A lock by the user stops them always. Before 0.6.0 this was `ipc.requireUnlocked` with the opposite meaning |

Status verbs (`ping`, `version`, `help`, `status`, `gpu`, `subscribe`) and `lock` always answer.

## Approval to read (0.8.0)

From 0.8.0 a connected add-on may not read by itself. The first data verb gets an answer with `"ok":false` and the error `approval_pending`, and BetterRecall asks the user. Send the request again after a second, for up to a minute. The other errors are `approval_denied` (BetterRecall asks again after 10 minutes at the earliest) and `approval_blocked`. The user can allow the program for 15 minutes or always. The approval is tied to the program file. A script can get a lasting approval only if it is one file that is started with its full path.

## Talking to the pipe

The pipe accepts only programs of the same Windows user in the same session, at medium integrity or higher (and, when `ipc.allowClients` is set, only the listed programs). A careful client also checks that the pipe's server is the installed `BetterRecall.Agent.exe` ([research notes](../versions/plan/research/research.md), 7.4). One request per line, UTF-8, at most 4096 bytes (128 KB for `gate` lines). Each answer is one line: `{"ok":true,"data":...}` or `{"ok":false,"error":"..."}`. `help` lists the verbs this connection may use with the current settings.

From a shell, the CLI sends one request and prints the answer:

```powershell
betterrecall ipc gpu
```

From Python (no extra packages):

```python
import json, subprocess

SID = subprocess.run(["whoami", "/user", "/fo", "csv", "/nh"], capture_output=True,
                     text=True).stdout.strip().split(",")[1].strip('"')
PIPE = rf"\\.\pipe\BetterRecall.{SID}"

def br(line: str):
    with open(PIPE, "r+b", buffering=0) as p:
        p.write((line + "\n").encode())
        reply = b""
        while not reply.endswith(b"\n"):
            reply += p.read(65536)
    r = json.loads(reply)
    if not r["ok"]:
        raise RuntimeError(r["error"])
    return r["data"]

print(br("status")["paused"])
```

## Example: give the GPU to an image generator

Since 0.4.5 BetterRecall moves its own models off the graphics card while another program runs AI work on it (`governance.gpuYield`). It finds such programs by itself: a process that loaded CUDA, DirectML, OpenVINO, TensorRT, ROCm or a llama.cpp GPU back end and holds at least 512 MB of video memory or keeps a compute engine 10% busy. Detection is checked every 5 seconds. An add-on can ask before it loads models, so the memory is free by the time it needs it:

```python
br("gpu yield 3600 ComfyUI")   # needs ipc.allowControl
# ... load models, generate ...
br("gpu release")
```

`gpu` answers `{"yielding":true,"mode":"cpu","programs":[{"pid":0,"name":"ComfyUI","vramMb":0,"runtime":"ipc"}],"requestedUntil":"..."}`. `gpu yield` stops any running GPU-holding worker before replying so GPU memory is free when it returns. Models that are not loaded yet also stay off the graphics card. While yielding, BetterRecall restarts its worker with its models on the NPU, or the CPU when there is no NPU; with `governance.gpuYield` `pause`, indexing also waits. The GPU comes back at least a minute after the last request or detected program, and not before the cooldown since the yield started (2 minutes, doubled each time a new yield starts within 10 minutes of the last one, up to 30 minutes), so an add-on that asks and releases in a loop cannot restart the worker in a loop.

## Events

`subscribe` turns the connection into a one-way stream of status lines (every change, and at least once a minute); `status.gpuYield` appears there while BetterRecall yields the GPU. `subscribe captures` streams one line per stored capture (id, time, kind, app: no text) plus `removed` events. Open a second connection for requests.

## Limits

- No verb changes settings, unlocks, deletes everything, exports or deletes replay files: those stay in the app behind Windows Hello or the password. `purge` can delete captures by time, app, site or id if both switches are on.
- Every data verb an add-on calls is written to the audit log (Settings, Audit log) with the pipe it came from.
- `search` is rate limited (`ipc.maxSearchPerMinute`) and capped (`ipc.maxResults`, `ipc.maxResponseBytes`).
- AI assistants should use the MCP server instead (`betterrecall mcp`), which asks before image and control tools.
