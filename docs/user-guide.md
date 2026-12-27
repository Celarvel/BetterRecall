# BetterRecall user guide

For BetterRecall 0.4.3 on Windows 11 (BetterRecall Lite also on Windows 10 2004 or later). Checkpoint 4b of the 0.4 plan extends this guide with the first-start tutorial.

## Install

1. Download `BetterRecall-Setup-<version>.exe` from [GitHub Releases](https://github.com/Celarvel/BetterRecall/releases) and run it. It installs for your user only; no admin rights are needed.
2. On the System check page, choose the edition: BetterRecall or BetterRecall Lite (see below). Setup preselects Lite when your PC is below its recommendations.
3. Choose how to get the models: all of them now, the minimum set, or later from Settings > Inference & Performance > Models. Downloads resume where they stopped.
4. BetterRecall starts after install and every time you sign in; turn that off in Task Manager > Startup apps. Its icon sits in the notification area.

On first start BetterRecall asks for consent before it captures anything, then runs a short benchmark to pick settings for your PC. In Settings > Inference & Performance > Processor and graphics, Image detail defaults to Automatic so it follows the benchmark's pick for this PC (or you can choose 70, 140 or 280 tokens).

## BetterRecall Lite

Lite does what Windows Recall does: it takes screen snapshots, reads the text on them on this PC, and lets you search that text, with the same encryption, Windows Hello lock and privacy controls. Its model download is about 1.0 GB instead of 3.1 GB or more; after the benchmark about 0.6 to 0.8 GB stay on the disk. It runs on Windows 10 2004 or later and on PCs without an AI accelerator.

Lite leaves out instant replay and the Replays page, mic and PC sound transcription, search by what a screen looked like (a screen is found by its text, app, site or time), name and address redaction, and the screenshot tools for AI clients and chat. Their settings stay visible, greyed, with the reason "Not in BetterRecall Lite". The explicit-content filter works in Lite too and is on by default. It uses its own small model.

To switch, open Settings > Inference & Performance > Models and choose Switch to Full or Switch to Lite. Your history, keys and settings stay either way. Switching to Lite deletes the full models only once all the Lite ones are in, so a switch made offline or cancelled keeps them; switching to Full downloads the full models, and screens Lite stored without text get searchable by look after the switch. The full edition needs Windows 11. Settings > Inference & Performance > Models also lists each model on its own: Download fetches it, Uninstall deletes an installed or partly downloaded one (what it does stops working until you download it again; your history stays).

Text recognition (OCR) has its own card in Settings > Inference & Performance > Models. Model: BetterRecall OCR (default on the full edition), BetterRecall OCR Lite (faster, a little less accurate; default on Lite), or the original PP-OCRv6 small (no Vietnamese accents, better on photos of Chinese and Japanese text). Quantization: Automatic, Full (fp32), Half (fp16) or int8. Smaller and int8 models read faster but make a few more mistakes. Only the chosen file is downloaded; the one it replaces is removed once it is in. BetterRecall OCR reads Latin script, Greek, Chinese and Japanese. For Korean, Russian or Thai, choose Windows as the engine and install the language in Windows.

Without a text recognition model, BetterRecall cannot hide passwords, card numbers and other private text. While any text redaction is on, new screens are therefore not saved and replays stay black until you download the model. A banner says so. Pictures that an earlier version saved without text recognition stay readable until you run "Update older captures".

Search uses BetterRecall Embedding 1.0 (BetterRecall Embedding 1.0 Lite on Lite). Its card in Settings > Inference & Performance > Models lets you pick the precision: Automatic (default), FP16 or INT8. Both builds pass the same accuracy tests; Automatic picks whichever runs fastest on your hardware (INT8 is usually faster on NPUs and processors, FP16 on graphics cards). Switching precision downloads the chosen build and removes the other once it is in, without re-embedding your history.

On a PC without a TPM both editions run, but BetterRecall says there is no security guarantee: Windows protects the key, so anyone signed in to your Windows account could open the history. Set a passphrase in Settings > Privacy & Security > Security to close that gap. This also works without Windows Hello.

## Everyday use

| Key | What it does |
|---|---|
| `Ctrl+Shift+Space` | Open search |
| `Ctrl+Alt+P` | Pause or resume capture |
| `Ctrl+Alt+R` | Save the instant replay (the last minutes of your screen) as a video |
| `Ctrl+Alt+Shift+X` | Panic: stop capture, clear memory and lock the history at once. If panic purge minutes is set, press it again within 10 seconds to also delete the last few minutes |

Change them on the Shortcuts page. A key that another app already holds shows a warning there.

- **Search:** type what you remember, in your own words. Results come in three groups: text on screen, what the screen looked like, and speech. Filter by time, kind, app or website. Right-click a result to copy it, save it or delete it.
- **Timeline:** browse a day hour by hour.
- **Replays:** saved replay clips. Play them, export them or delete them. Private text that has just appeared stays readable in a replay until text recognition has read the screen (a few seconds, on a slow PC up to a minute). Look through a replay before you share it.
- **Home:** what is running, with switches for each feature.
- **Animations:** windows, pages, dialogs, menus and buttons animate at your screen's refresh rate (up to 120 Hz and above). Turn off **Animation effects** in Windows (Settings > Accessibility > Visual effects) and BetterRecall stops animating too.

## Privacy controls

- **Pause:** from the tray, Home or `Ctrl+Alt+P`. Pauses can end on their own after a set time. A pause, the pause after panic and your lock stay on when BetterRecall or the PC restarts, and automatic updates wait until you resume and unlock.
- **Exclusions:** Settings > Privacy & Security > Privacy lists apps, folders and window titles that are never captured. While a window of an excluded app is visible, that screen is not saved. When it is in front, or visible on every captured screen, nothing is saved, and Home says so.
- **Private browser windows:** skipped in the browsers BetterRecall knows. These are Chrome, Edge, Brave, Vivaldi, Opera, Arc, Chromium, Thorium, Yandex Browser, Cốc Cốc, Whale, Comet, Iridium, Slimjet, Maxthon, 360, QQ, Sogou, Ulaa and the Avast, AVG and CCleaner browsers, and also Firefox, LibreWolf, Waterfox, Floorp, Zen, Pale Moon, Basilisk, SeaMonkey, IceCat, Tor Browser and Mullvad Browser. Tor Browser and Mullvad Browser are always private, so they are never captured. In any other browser a private window is skipped only when its title says InPrivate, Incognito or Private Browsing. If you use one, add it to the excluded apps.
- **Lock:** lock the history from Home or with a lock hotkey you assign on the Shortcuts page, or let it lock with Windows (Settings > Privacy & Security > Security). Panic locks it too, and capture stays paused ("after panic") until you unlock. Reading it again needs Windows Hello or your unlock password.
- **Relock:** after you unlock, the history stays open while you use BetterRecall and locks again after 30 minutes with no mouse or keyboard input while it is in front, and at once when you switch to another window. Settings > Privacy & Security > Security changes both: 15, 30 or 60 minutes in front; Instant, 5, 10, 15, 30 or 60 minutes in the background. These locks do not stop AI apps and scripts while "Keep scripts, MCP and Recall Gate working while BetterRecall locks itself" is on (the default): they can read your history until you press Lock or the panic key. While it is off, they can read it for a set time after each unlock ("MCP and command line stay unlocked for", 15 minutes by default), even while BetterRecall is behind another window.
- **Key protection:** a TPM key, a passphrase or Windows (DPAPI) protects the key that encrypts your history. Data protected by the TPM or by Windows cannot be opened on another PC, after a TPM clear or after Windows is reinstalled. Create a recovery code in Settings > Privacy & Security > Security and keep it outside this PC; the locked screen then offers "Use a recovery code". If the TPM stops working while BetterRecall runs, a banner offers to protect the key with a passphrase at once. To use a passphrase, choose it under Key protection and save. BetterRecall checks that it is you, with Windows Hello or your unlock password, and asks for the passphrase each time it starts. When there is no history yet, on a new install or after Delete everything, the locked screen asks you to choose a new passphrase and to type it twice. If you forget it, only a recovery code opens your history. On a PC with neither Windows Hello nor an unlock password nothing can check who sets a passphrase, so anyone at the unlocked PC could set one and shut you out: set an unlock password and create a recovery code. Changing from a passphrase to another protection asks for the passphrase. If another program weakens this setting in the settings file, BetterRecall keeps the key as it is and puts the setting back.
- **Forgotten passphrase:** on the locked screen, choose "Use a recovery code" above "Forgot passphrase? Wipe all data" and type the code. Your history opens, but the forgotten passphrase stays until you change it. Right after that, set Key protection to Automatic in Settings > Privacy & Security > Security and save; the old passphrase is not needed. Then you can choose a new passphrase. If your unlock method is Password, do this before BetterRecall locks again: after a lock it asks for the password, and changing the protection needs the old passphrase again. If that happens, restart BetterRecall and use the code again. Without a recovery code, a forgotten passphrase cannot be replaced, and the history stays closed.
- **History copied back later:** If you opened BetterRecall with a recovery code while `store.db` was missing, and you copy the store back later but it does not open: close BetterRecall, rename `keys\datakey.bin`, rename `keys\datakey.bin.kept-<time>` to `datakey.bin` and start again. Do this before you change Key protection or use Delete everything. The `keys` folder is next to `store.db`. If a recovery code is refused with "This code belongs to an earlier history.", it was made before the history was deleted or replaced; use the newest code.
- **Delete:** the Danger zone page deletes a time range, one app or everything. A time range also takes sound that started earlier and runs into it. A result's menu in search deletes that capture, or everything from its app or website. Delete everything also removes AI chats, Recall Gate rules with their saved variables, the search history and the audit log; settings, downloaded models, the unlock password and saved keys for AI and integrations stay. Replays you saved stay until you delete them on the Replays page or use Delete everything; BetterRecall tells you when some from the deleted time are left.
- **OS Integrity:** an optional check (Settings > Privacy & Security > Security > OS Integrity, off by default) that looks for common Windows backdoors and weak settings when BetterRecall starts. It only reports: each finding says what you can do yourself, and you can Ignore it or Ignore all. BetterRecall never changes Windows settings and never asks for admin rights for it. A finding it could not read is shown as "not checked".
- **Cloud AI:** off by default.
- **Network:** on its own BetterRecall connects only to GitHub, to check for signed updates, and to Hugging Face, to download models. Both wait until you have given consent and finished the first-run pages. Automatic updates are on by default; turn them off in Settings > Diagnostic & Feedback > About and BetterRecall checks only when you ask. If some models are installed, missing files of that set are downloaded too. Models you left for later or removed stay away until you download them.
- **Privacy changes need you:** lowering privacy protection (turning off exclusions, redaction, text recognition, NSFW filtering, OS Integrity, automatic updates, the placeholders in AI Rule Assist, unlock, key protection or own-window hiding, switching to Lite, shortening the panic delete time, enabling audio, IPC, MCP, Cloud AI, images for Local AI, or raising `log.level`) and first-run consent require a fresh Windows Hello check or your unlock password within the last 60 seconds. BetterRecall keeps a signed copy of those settings in `keys\settings-guard.json` and restores any out-of-app edits that lower privacy the next time the data key is loaded, writing a toast, an audit entry, and a hash-chained line in `logs\privacy.log` (always recorded regardless of `log.level`). The honest limit: this raises the cost and leaves a visible trail for programs running as your Windows user, but it cannot make same-user tampering impossible on its own — isolating secrets from same-user code is planned for 1.0 with a VBS enclave.

## MCP (AI tools on your PC)

Turn on Settings > Privacy & Security > IPC and MCP > MCP server, then add BetterRecall to your AI tool:

The CLI lives at `%LOCALAPPDATA%\BetterRecall\app\bin\betterrecall.cmd` and is not on `PATH`:

```powershell
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" mcp clients
& "$env:LOCALAPPDATA\BetterRecall\app\bin\betterrecall.cmd" mcp add <client>
```

`betterrecall mcp snippet <client>` prints the config to paste by hand. Each tool has its own switch in the Tools list on the MCP page; change settings is off by default. Tools that only read text, such as search, one capture, the app timeline and transcripts, never ask once the MCP server is on; turn off the ones you don't want to share. A request to save a replay, send images, pause capture or change settings asks you first in a Windows dialog (Allow once, Allow for 15 minutes when BetterRecall can identify the program by its path, signer or file hash, or Deny); script hosts such as PowerShell only get Allow once. Image, pause and settings requests always ask, even with Bypass Permissions on; a settings request lists what it will change and can only make BetterRecall more private. Locking or panic ends every standing approval and cancels an open request.

## Recall Gate

Recall Gate runs your own rules when something happens in BetterRecall: a capture, an app switch, idle, lock, a schedule. Rules live in Settings > Privacy & Security > Recall Gate, or open the Recall Gate item in the menu.

Select **Open editor** to edit rules in their own window. The visual view (the default) shows each rule as a flow of steps you can add, drag, connect and change in the properties panel. The code view shows the same rules as TOML. Switch views with the buttons at the top; each view has a **Docs** button that opens its guide beside the editor. Rules with PowerShell, programs, file writes or web requests, and rules that run while BetterRecall is locked, ask for Windows Hello or your password when you save. Locking BetterRecall closes the editor.

Recall Gate triggers are not real-time. Triggers that depend on what BetterRecall read from the screen or heard (on-screen text and entities, transcripts, frames blocked by the nudity filter or missing text recognition, model health) fire only after BetterRecall has processed the frame or audio: seconds later, and minutes later when BetterRecall is behind, on battery, or after a pause or lock. The editor marks these triggers "Delayed". For instant reactions to keys, windows or sound, use a tool built for that, such as AutoHotkey or Python. With the explicit-content filter on, rules that use on-screen text start only after the image check.

With Settings > Integrations > Home Assistant on, a rule can start when a Home Assistant entity changes state (for example a door sensor turning on) and can call Home Assistant services. BetterRecall keeps one connection open while such a rule exists, reconnects on its own, and shows a banner when it keeps failing to connect.

AI tools can read and change rules through the MCP tools in the Recall Gate group (all off by default). Every change asks you first and shows what will change. An AI tool cannot save a rule that would need Windows Hello or your password; save those yourself in the editor.

## Updates and uninstall

BetterRecall checks GitHub Releases every 4 hours and installs a signed update while you are away from the PC. An update that repairs a critical problem is installed at once. To do it yourself, turn off Install updates automatically in Settings > Diagnostic & Feedback > About and use Check for updates and Install there. Uninstall from Windows Settings > Apps > BetterRecall; the uninstaller asks whether to keep your history. If you choose to delete everything and a file is still open in another program, the last page lists what is left. Close that program and delete it yourself. On a metered connection, automatic downloads of updates and models wait; checks and downloads you start yourself still run. New AI models that come with an update always wait for an unmetered connection. The one exception is an update that replaces a withdrawn signing key: with automatic updates on, it does not wait, and a notification tells you. If its download fails twice, it waits too.

If a new version has new AI models, BetterRecall downloads them together with the update, before it installs. An automatic update shows a notification with both sizes first. The new models replace the old ones; until then the old ones keep working. Setup does the same when you run it yourself to upgrade. Without internet, or if the models take longer than 30 minutes, the upgrade still works and BetterRecall downloads the rest later.

If About names "Claude - Evaluation Build Only" as the signer, this is a test build without updates. Install a release from GitHub over it; your data and settings are kept.

## Developer Mode

Developer Mode (Settings > Diagnostic & Feedback > About > Developer Mode) is for testing BetterRecall without clicking through security prompts. Turning it on takes three steps in order:
1. Confirm the warning dialog after its 10-second countdown.
2. Confirm it is you with Windows Hello or your unlock password.
3. Approve the Windows administrator (UAC) prompt showing **Windows PowerShell** from **Microsoft Windows** (this creates a machine-level flag under `HKLM\SOFTWARE\Celarvel\BetterRecall\DeveloperMode` so another program under your user account cannot enable Developer Mode silently).

Developer Mode is active only when both the setting and the machine-level flag are present. If you decline the UAC prompt, Developer Mode stays off. Turning it off removes the machine-level flag and takes effect at once without a UAC prompt.

What Developer Mode relaxes while it is on:
- **Unlock:** the unlock password and Windows Hello are not required (your stored `security.requireUnlock` setting is kept and applies again when Developer Mode is off; the agent log shows it as `requireUnlock=true (off: Developer Mode)`).
- **Privacy prompts and guard:** confirmation prompts for privacy changes are skipped, and the settings guard does not restore privacy settings changed outside the app.
- **Install integrity:** damaged or changed program files are logged to `integrity.log` (`dev mode: not enforced`) and raise a red banner instead of stopping startup or refusing connections. A revoked release signing key is never relaxed and still stops.

Banners and taint:
- **Red banner (every page):** shown while Developer Mode is on ("Developer Mode is on. Unlock password and Windows Hello are off. Security, privacy and integrity are not guaranteed."). If a program file fails its integrity check while Developer Mode is on, a second red banner reports "Program files are damaged or changed (Developer Mode: not enforced)".
- **Yellow banner (every page):** turning Developer Mode on writes `<home>\developer-mode-used`. Even after you turn Developer Mode off, every page shows a yellow banner ("Developer Mode was used on this PC. Security, privacy and integrity are not guaranteed until you delete all data and reinstall.").

Fake inference:
Fake inference is a separate switch under Developer Mode on the About page. It is off by default and shown only while Developer Mode is active (setting plus machine-level flag); turning Developer Mode off also turns it off. While it is on, new captures get placeholder results from deterministic test vectors instead of the AI models, so search results are meaningless, a yellow banner shows on every page, and re-OCR and re-embed do not run.

Returning to a guaranteed state:
Delete all BetterRecall data (the Danger zone page, or uninstall with data removal) and reinstall BetterRecall from an official signed release.

## Problems

Report bugs on [GitHub Issues](https://github.com/Celarvel/BetterRecall/issues). Security problems go to [private security advisories](https://github.com/Celarvel/BetterRecall/security/advisories/new).
