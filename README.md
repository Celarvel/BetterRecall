**[AI Content Warning: AI Agents was used to assist with coding]**

<p align="center"><img src="docs/images/banner.png" alt="BetterRecall" /></p>

<p align="center">
  <a href="https://github.com/Celarvel/BetterRecall/releases">Download</a> ·
  <a href="docs/user-guide.md">User guide</a> ·
  <a href="#mcp-use-your-history-from-ai-tools">MCP</a> ·
  <a href="https://github.com/Celarvel/BetterRecall/issues">Report a problem</a>
</p>

BetterRecall is a local alternative to Windows Recall. It keeps an encrypted history of your screen, and of speech it hears, and lets you search it in your own words: "the invoice from Acme", "that flight to Tokyo", "what was said in standup". It also keeps an instant replay buffer, so you can save the last minutes of your screen as a video.

<p align="center">
  <img src="docs/images/search-dark.png" width="49%" alt="Search window" />
  <img src="docs/images/home-dark.png" width="49%" alt="Home page, dark" />
</p>
<p align="center">
  <img src="docs/images/timeline-dark.png" width="49%" alt="Timeline" />
  <img src="docs/images/home-light.png" width="49%" alt="Home page, light" />
</p>

Screenshots show the real app running on demo data (`--mock`).

**Status:** beta, newest release 0.7.1-beta. Windows 11 x64; the Lite edition also runs on Windows 10 2004 or later. Linux is planned; macOS is not.

## Privacy

- Everything stays on your PC. Images and text are embedded on your NPU or GPU with BetterRecall Embedding, a model based on EmbeddingGemma 2; nothing is uploaded for search.
- The history is encrypted with a key that a TPM key, a passphrase or Windows (DPAPI) protects; Windows Hello only asks for consent before the history is shown. Data protected by the TPM or by Windows cannot be opened on another PC, after a TPM clear or after Windows is reinstalled. A passphrase or a recovery code (Settings > Privacy & Security > Security) can.
- It skips private windows of the browsers it knows (Chrome, Edge, Brave, Firefox and others, see the [user guide](docs/userguide/privacy.md)), apps you exclude and explicit images, and removes card numbers and similar details from stored text.
- With its default settings, BetterRecall connects only to GitHub Releases, to check for signed updates, and to Hugging Face, to download models. Updates and automatic model downloads wait until you have given consent and finished the first-run pages, or until BetterRecall has been in use for a day after consent. Setup itself downloads the models you choose there. If you turn on the experimental AMD support, Windows may also download AMD packages from Microsoft. Automatic updates are on by default: BetterRecall checks every 4 hours and installs a new version while you are away. You can turn that off in the first-run pages or in Settings, and then it checks only when you ask. Models are downloaded when you choose them; if some are already installed, missing files of the set are fetched too. Models you left for later or removed are not. Two groups of features can send more, and both are off by default. **AI features** talk to the AI provider you set up, in the cloud or on this PC: Describe sends one image that you have previewed, only when you click Send. AI Ask searches your history and answers with sources; each chat shows which captures it would send, with sensitive details redacted, and sends them only after you allow it. **Recall Gate** runs rules that you write; they can call web addresses, webhooks and Home Assistant and send screenshots, each after you have turned it on. Turn a feature off to stop its connections.

The full text is in the [privacy policy](PRIVACY.md).

## Install

1. Download `BetterRecall-Setup-<version>.exe` from [Releases](https://github.com/Celarvel/BetterRecall/releases).
2. Run it. It installs for your user only (no admin rights) and asks how to get the models: all of them now (about 3.1 GB, Lite about 1.0 GB), the minimum set (about 1.9 GB, Full only), or later from the Models page. Downloads resume where they stopped.
3. BetterRecall starts after install and on every sign-in (turn that off in Task Manager > Startup apps). Open search with `Win+Shift+J`.

Updates are checked against GitHub Releases and verified with the release signature before they install. Uninstall from Windows Settings > Apps; you choose whether your history is kept.

## First steps

- `Win+Shift+J` opens search, `Ctrl+Alt+P` pauses capture, `Ctrl+Alt+R` saves the replay, `Ctrl+Alt+Shift+X` is the panic key: it stops capture, clears what is held in memory, and locks the history at once. If you set panic purge minutes, pressing it a second time within 10 seconds also deletes that many recent minutes. In the tray menu, click Panic a second time within 30 seconds. All can be changed on the Shortcuts page.
- The Home page shows what is running and turns features on and off.
- Timeline browses your day; Replays holds saved clips.
- The [user guide](docs/user-guide.md) walks through the rest.

## MCP: use your history from AI tools

BetterRecall includes an MCP server, so AI tools on your PC can search your history when you ask them to. It is off by default; turn it on in Settings > Privacy & Security > IPC and MCP. At first, AI tools can only read text from your history and lock BetterRecall. Tools that return images, change settings, control recording or run Recall Gate rules are off until you turn them on. Results go only to the tool that asked, but an AI tool that works in the cloud sends them there.

Set up a client on the MCP page of the app or from the command line. The CLI is installed at `%LOCALAPPDATA%\BetterRecall\app\bin\betterrecall.cmd`; it is not on `PATH`, so in PowerShell:

```powershell
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" mcp clients
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" mcp add cursor
```

`add` writes a `betterrecall` entry into the client's own config file, leaves every other entry alone and keeps a backup next to it. `betterrecall mcp snippet <client>` prints the config to paste by hand instead.

| Client | Setup |
|---|---|
| Claude Desktop, Cursor, Windsurf, VS Code (Copilot), Antigravity, Gemini CLI, Codex CLI, Muse Code | `betterrecall mcp add <client>` |
| Claude Code | `betterrecall mcp snippet claude-code` prints the `claude mcp add` command |
| DeepSeek Harness, Zed, Cline, others | `betterrecall mcp snippet <client>` |

The server command is `%LOCALAPPDATA%\BetterRecall\app\bin\betterrecall-mcp.exe` with no arguments, for any other client.

## System requirements

Estimates from the code's defaults and the dev PC's measurements. BetterRecall chooses the device for each AI model while you use it.

**Minimum**

BetterRecall comes in two editions from the same installer (0.4.2). **Lite** does what Windows Recall does: screen snapshots, screen text (OCR), text search over them, the explicit-content filter and the same security. **Full** adds instant replay, sound transcription, search by picture content, name and address redaction and screenshot tools for AI. Setup preselects Lite when its hardware check warns, and you can switch either way later in Settings > Inference & Performance > Models; the history and keys stay.

| Part | Lite | Full | Why |
|---|---|---|---|
| OS | Windows 10 2004 (build 19041) or later, x64 | Windows 11 (build 22000) or later, x64 | Capture without the yellow border and Windows Hello for the app window need Windows 11. Below build 19041 Setup refuses; between 19041 and 22000 only Lite installs, with no security promises. Windows on Arm is untested (x64 build only) |
| Runtime | Nothing to install | Nothing to install | Release builds ship the Microsoft Visual C++ 2015-2022 runtime DLLs next to the agent and worker (app-local). If they are missing, the agent says so instead of starting the worker |
| CPU | 4 cores, x64 | 4 cores, x64 | Lite runs its text model and OCR on the CPU (OCR is about 1 s of CPU per screen). Full without an NPU or usable GPU also runs image embeddings and speech on the CPU: it works, but indexing lags behind |
| RAM | 8 GB | 8 GB | With less memory, choose a shorter replay (60 s). The replay ring stays in RAM (about 90 MB per monitor at the default 120 s and 6 Mbit/s) |
| GPU | Any DirectX 11 GPU with a WDDM driver | DirectX 11 GPU with a WDDM driver and a hardware video encoder | Screen capture uses Desktop Duplication. Replay needs a hardware encoder (H.264, HEVC or AV1); with none, turn instant replay off |
| Disk | SSD with about 26 GB free | SSD with about 35 GB free | The app takes about 0.6 GB; the model download about 1.0 GB (Lite) or 3.1 GB (Full; 5.4 GB with the optional second search model SigLIP 2). All versions of a model stay on the disk, because a model can move to another device. The history may grow to `storage.maxGb` (20 GB by default), and capture pauses under `storage.minFreeGb` (25 GB by default); lower both on a small disk |
| Security | TPM 2.0 recommended | TPM 2.0 recommended | Without a TPM BetterRecall runs but makes no security guarantee: the data key is protected by Windows (DPAPI) unless you set a passphrase. Without Windows Hello, an unlock password can guard reads |

**Recommended**

| Part | Recommendation | Why |
|---|---|---|
| OS | Windows 11 24H2 or later | The tested path |
| CPU | Intel Core Ultra (Meteor Lake or later) | Its NPU runs embeddings, OCR and the NSFW check through OpenVINO at almost no CPU cost (OCR about 0.1 s of CPU per screen). Keyframe encoding measured 0.45% CPU on average. AMD and NVIDIA systems use the GPU through DirectML instead; other NPUs are not used yet |
| RAM | 16 GB | Full 768-dimension vectors, the 120 s replay and room for the worker's models |
| GPU | GPU with an AV1 encoder (Intel Arc or Xe, NVIDIA RTX 40, AMD RX 7000) | Smallest replay clips, with encoding off the CPU |
| Disk | NVMe SSD with 64 GB or more free | Room for the default 20 GB history cap, the 25 GB free-space reserve, models and replay clips |
| Security | TPM 2.0 plus Windows Hello (face or fingerprint) | Silent key unlock and a quick read gate |

**Setup's hardware check**

The app runs on the minimum above, but Setup warns (and preselects Lite) when the PC has fewer than 6 CPU cores, less than 12 GB of RAM, or no AI accelerator. An Intel NPU counts as the accelerator. Without one, a dedicated GPU of about 3.2 TFLOPS (FP32, theoretical) or more counts, such as a GTX 1060, RX 570 or RTX 3050. After the models download, Setup also runs them once and warns when the default settings would keep the chosen device more than 20 % busy.

## Build

Requirements on Windows x64:

- Visual Studio Build Tools with the C++ workload and a Windows 10/11 SDK (for the MSVC linker and `rc.exe`), and Python 3.11 or later.
- Rust toolchain via [`rustup`](https://rustup.rs): the toolchain pinned in `rust\rust-toolchain.toml` (1.101.0, `x86_64-pc-windows-msvc`); rustup installs it on the first build, or run `rustup toolchain install 1.100.1` beforehand on a machine that builds offline. The agent (`BetterRecall.Agent.exe`, `rust\crates\br-agent` with `br-core`) and the inference worker (`BetterRecall.Worker.exe`, `rust\crates\br-worker`) are written in Rust, like the CLI, the MCP server and the interface. Since 0.4.3 the build needs no .NET SDK.

Build a full layout into `artifacts\dev\` with `python Scripts/dev_build.py` (add `--test` to run `cargo test` first), or the crates alone with `cargo build` in `rust\`. The native DLLs the agent and worker load come from pinned NuGet packages (downloaded and SHA-512 checked by `Scripts/native_deps.py`) and the repo's `native\` folder. See `Scripts/models/prepare_all.py` or download the exported models from [Hugging Face](https://huggingface.co/Celarvel/BetterRecall-models).

## Feedback and support

- Bugs and ideas: [GitHub Issues](https://github.com/Celarvel/BetterRecall/issues). Please paste logs only after reading them; they never contain captured text, but may contain app names.
- Security problems: report them privately through [GitHub security advisories](https://github.com/Celarvel/BetterRecall/security/advisories/new), not in public issues.
- Donations: [celarvel.com/BetterRecall/donations](https://celarvel.com/BetterRecall/donations). BetterRecall stays free; donations and sponsors fund Celarvel's work on it.

## Links

- Source: [github.com/Celarvel/BetterRecall](https://github.com/Celarvel/BetterRecall)
- Models: [huggingface.co/Celarvel/BetterRecall-models](https://huggingface.co/Celarvel/BetterRecall-models)
- Docs: [`docs/`](docs/README.md)

## Code signing policy

Releases have no Windows signature yet. [CODE_SIGNING.md](CODE_SIGNING.md) says what will be signed, who approves it and how releases are built.

## Licence

BetterRecall is published by Celarvel under AGPL-3.0-only ([`LICENSING.md`](LICENSING.md)). The models keep their own licences.
