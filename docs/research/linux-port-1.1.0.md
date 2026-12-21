# BetterRecall on Linux: port research for 1.1.0

Status: initial research, written 2026-12-21 against branch `v070` (HEAD `dc863ee`). No code changed.
Scope: what a Linux port of BetterRecall needs, what it can and cannot promise, and a proposed architecture and work plan.
Inputs: code under `rust/crates`, `rust/vendor/gpui-ce`, the cargo registry copy of `gpui_ce_linux-0.3.0`, `E:\System Architecture Documentation\BetterRecall\BetterRecall.agents.md` and `System Capabilities.md`, and web sources linked inline. Claims marked **(unverified)** come from memory or one weak source and need checking before anyone relies on them.

## Contents

1. Product target (decided)
2. Summary of conclusions
3. Inventory of Windows-only code
4. Linux equivalents per subsystem
5. Desktop and compositor matrix, version floors
6. Assessment: ports cleanly / new backend / cannot match
7. Proposed architecture
8. Phases, effort, risks
9. Open questions
10. Sources

---

## 1. Product target (decided)

The user has set the target. It is not an open question:

- **Distros:** almost all Arch-based (Arch, Manjaro, EndeavourOS, CachyOS) and Debian-based (Debian, Ubuntu and flavours, Linux Mint, Pop!_OS, elementary OS, Zorin, and similar) distributions.
- **Desktops:** whatever they run: GNOME, KDE Plasma, Xfce, Cinnamon, MATE, LXQt, Budgie, COSMIC, and tiling window managers (Hyprland, Sway, i3).
- **Sessions:** both Wayland and X11.
- **Out of scope:** Fedora and openSUSE, except as a note (Section 6.5).

The design below therefore assumes many capture paths, many "which window is focused" providers, and graceful degradation, instead of picking one desktop.

## 2. Summary of conclusions

1. **The workspace does not build for Linux today.** The `windows` crate is an unconditional dependency of `br-agent`, `br-core`, `br-worker`, `br-contracts` and `br-installer` (see each `Cargo.toml`, `[dependencies.windows]`). Only `br-ui` gates it behind `[target.'cfg(windows)']`. 165 source files (about 2,700 references) touch Win32/WinRT. A Linux `cargo check` was not attempted for this report; it is expected to fail at the dependency level.
2. **About half the code is portable already:** store, search, settings, crypto primitives, privacy policy and redaction, Recall Gate engine, MCP, trust chain, model catalog, worker model pipelines. `br-trust` and `br-sign` have zero Windows references.
3. **Useful seams exist** for key protection (`TpmProvider`, `DpapiProvider`, `HelloProvider` in `br-core/src/crypto/key_vault.rs`), capture (`CaptureSubsystem` in `br-agent/src/seams.rs`), encoders (`VideoEncoder`), audio (`CaptureStream`), worker transport (`WorkerStream`, `WorkerLauncher`, `PipeIo`) and inference (`IInferenceBackend`). **Missing seams:** window inspection, UI Automation guardrails, the named-pipe server and peer checks, the tray/hotkey/session message window, `native.rs`, data paths and ACLs (`br-contracts/src/layout.rs`), and the whole UI platform module.
4. **Screen capture works on every target, but not silently on Wayland.** Wayland capture goes through the xdg-desktop-portal ScreenCast API, which shows a consent dialog; with ScreenCast v4 restore tokens the user is asked once, not on every start ([portal docs][portal-sc]). Some backends (Pantheon v3, Cinnamon Wayland) cannot persist or cannot cast at all.
5. **Per-window exclusion and own-window capture protection cannot match Windows on Wayland.** No generic Wayland protocol lets a client read other windows' positions or mark itself "exclude from capture". KDE Plasma 6.6+ has a per-window `excludeFromCapture` flag, reachable through KWin scripting ([KWin MR 8442][kwin-8442]); GNOME has nothing. On X11 exclusion masking works as on Windows, but any X11 client can read any window, so the threat model is weaker.
6. **Key protection maps well.** `tpm_seal.rs` already marshals raw TPM 2.0 commands and only uses Windows TBS as transport; on Linux the same bytes go to `/dev/tpmrm0`. Windows Hello is used as a yes/no consent gate (`UserConsentVerifier`), and polkit `auth_self` through PAM (password, fingerprint) is a close equivalent. DPAPI's fallback role has no equal-strength Linux counterpart: the Secret Service lets any same-user process read unlocked secrets ([ArchWiki][archwiki-keyring]).
7. **The no-network guarantee can be stronger on Linux than on Windows.** The worker can be locked with seccomp (no `AF_INET`/`AF_INET6` sockets) on every supported kernel, plus Landlock TCP rules on kernel 6.7+ ([kernel docs][landlock]). Today the guarantee is an app-level policy (`ai.enabled` and friends, agents doc 2.6).
8. **ML inference ports with changes.** ONNX Runtime and OpenVINO both run on Linux; DirectML, Windows ML (AMD Experimental) and Windows OCR do not. The GPU-vendor-neutral replacement for DirectML is ONNX Runtime's WebGPU EP over Vulkan ([ORT WebGPU][ort-webgpu]); the ROCm EP was removed in ORT 1.23 ([ORT ROCm][ort-rocm]).
9. **GPUI already has a Linux backend** (Wayland and X11, wgpu, IME through text-input-v3 and XIM, fractional scaling, layer-shell, XDG notifications): `gpui_ce_linux-0.3.0`, about 18,200 lines. Known gaps: GNOME text scaling, X11 scale guess, client-side window positioning.
10. **Recommended 1.1.0 shape:** native `.deb` (own signed apt repository) and AUR/pacman packages as first-class; AppImage as a degraded catch-all; Flatpak deferred. Glibc floor 2.35 (Ubuntu 22.04), recommended baseline Ubuntu 24.04 / Debian 12 / Mint 22 / current Arch. Replay buffer and per-app audio are candidates to defer to 1.2 to keep 1.1.0 achievable. Rough effort: 42 to 60 person-weeks.

## 3. Inventory of Windows-only code

Method: `grep` for `windows::`, `windows_sys::`, `#[cfg(windows)]` and `Win32::...` paths over `rust/crates`, then targeted reads. "Files" counts source files (tests listed separately) that import Windows APIs; "lines" is the total size of those files, so it is an upper bound on Windows-specific lines. The real platform-specific share is lower: for example `host/agent_host.rs` is 7,066 lines with 12 Windows references.

### 3.1 Totals per crate

| Crate | .rs files | Total lines | Files touching Windows APIs | Windows API refs | Note |
|---|---|---|---|---|---|
| br-agent | 147 | 101,275 | 57 (51 src) | 292 | capture, replay, audio, host, guardrails |
| br-ui | 89 | 79,567 | 19 | 98 | `platform/` + scattered |
| br-core | 106 | 58,408 | 27 | 88 | crypto, IPC, paths |
| br-worker | 79 | 38,103 | 19 | 87 | hosting, inference loading, Windows OCR |
| br-installer | 33 | 19,933 | 21 | 154 | entire crate Windows-only |
| br-contracts | 33 | 14,293 | 6 | 31 | layout, usage counters, dev mode |
| br-osintegrity | 10 | 5,849 | 1 | 22 | `win.rs`, Windows-only checks |
| br-conformance | 28 | 5,252 | 8 | 20 | test harness |
| br-mcp | 7 | 4,185 | 2 | 8 | relay restart, registry |
| br-fetch | 6 | 3,837 | 2 | 6 | file APIs |
| br-mcp-clients | 7 | 3,285 | 1 (test) | 1 | client config paths |
| br-sign | 6 | 2,547 | 0 | 0 | portable |
| br-trust | 8 | 2,378 | 0 | 0 | portable |
| br-integrity | 3 | 2,141 | 1 | 5 | message box only |
| br-cli | 3 | 1,036 | 1 | 2 | console code page |

Cargo gating: `windows = 0.62` is unconditional in `br-agent/Cargo.toml`, `br-core/Cargo.toml` (plus `windows-future`), `br-worker/Cargo.toml`, `br-contracts/Cargo.toml`, `br-installer/Cargo.toml`. `br-ui/Cargo.toml` line 31 gates it. Only 8 files use `cfg(not(windows))` today (mostly in `br-ui`).

### 3.2 By subsystem

Sizes are "files / lines of those files" (src only).

| Subsystem | Crate: files | Size | Windows APIs used | Linux counterpart (Section 4) |
|---|---|---|---|---|
| Screen capture | br-agent `capture/output_capture.rs`, `wgc_capture.rs`, `wgc_borderless.rs`, `gpu_devices.rs`, `monitor_selection.rs`, `output_rotation.rs`, `video_scaler.rs`, `keyframe_pipeline.rs` | 8 / 7,657 | DXGI Desktop Duplication, D3D11, WGC (WinRT `Graphics.Capture`), GDI monitors, registry (border state), `StationsAndDesktops` | 4.1 |
| Replay (GPU ring + encoders) | br-agent `replay/*` (9 files) | 9 / 5,918 | D3D11, DXGI, Media Foundation H.264/HEVC, oneVPL AV1 (`vpl_av1_encoder.rs`), `VirtualAlloc` packet ring, QPC | 4.10 |
| Codecs | br-agent `codecs/vpl.rs` | 1 / 330 | `LoadLibrary` of `libvpl.dll` (AVIF/JXL are portable C libs) | 4.10 |
| Audio | br-agent `audio/wasapi.rs`, `session_meter.rs`, `audio_devices.rs`, `aac_encoder.rs` | 4 / 1,705 | WASAPI loopback, process loopback (`AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`), audio sessions, MF AAC | 4.9 |
| Guardrails (privacy) | br-agent `guardrails/browser_badge.rs`, `password_probe.rs`, `window_inspector.rs`, `service.rs` | 4 / 1,652 | UI Automation (private-mode badge, address bar, password fields), `EnumWindows`, DWM frame bounds, `GetWindowDisplayAffinity` | 4.2, 4.3 |
| Host: tray, hotkeys, session events | br-agent `host/message_window.rs` | 1 / 1,022 | `Shell_NotifyIcon` (tray + balloons), `RegisterHotKey`, `WTSRegisterSessionNotification`, WinEvent foreground hook, raw input | 4.11, 4.12 |
| Host: approval dialog | br-agent `host/mcp_approval.rs` | 1 / 1,081 | TaskDialog, window foreground rights | UI process dialog |
| Host: autostart, launcher | br-agent `host/shell.rs`, `ui_tether.rs` | 2 / 507 | HKCU `Run`, named events, Job Objects | 4.13, 4.7 |
| Host: governance | br-agent `scheduling/governance.rs`, `fullscreen.rs`, `gpu_apps.rs`, `host/hardware_probe.rs`, `diag_log.rs`, `native.rs` | 6 / 2,563 | `SHQueryUserNotificationState` (QUNS), power status, PDH GPU counters, SetupAPI NPU, DXGI adapters, EcoQoS | 4.12, 4.8 |
| Host: updater, storage, gate actions | br-agent `host/update.rs`, `storage_guard.rs`, `gate/actions.rs`, `gate/pipe_action.rs`, `gate_host.rs` | 5 / 5,674 | file APIs, named pipes, Job Objects, ACLs, WTS | 4.7, 4.14 |
| Process hardening | br-agent `security/memory_isolation.rs`; br-worker `hosting/hardening.rs`, `memory.rs`, `power.rs`, `cpu_topology.rs` | 5 / 1,342 | WER off, working-set lock, mitigation policies, DLL search order, EcoQoS | 4.8 |
| Worker supervision | br-agent `worker/worker_supervisor.rs`, `kill_on_close_job.rs`, `vc_runtime.rs` | 3 / 1,731 | named pipe with SDDL, Job Object kill-on-close, VC++ check | 4.7 |
| Key protection | br-core `crypto/hello_interop.rs`, `tpm_seal.rs`, `key_vault.rs`, `win32.rs`; `integration_secrets.rs` | 5 / 3,255 + `win32.rs` 676 | WinRT `UserConsentVerifier`, TBS, NCrypt Platform Crypto Provider (legacy RSA keys), DPAPI, `VirtualLock`, `CryptProtectMemory` | 4.5, 4.6 |
| IPC | br-core `ipc/pipe_server.rs`, `pipe_client.rs`, `pipe_stream.rs`, `process_info.rs`, `local_api.rs` | 5 / 2,395 | named pipes, SDDL user-only + medium IL, peer image path + token, PID reuse guard, `GetExtendedTcpTable` (local API owner PID) | 4.7 |
| Paths, ACLs, panic reports | br-contracts `layout.rs`, `panic_report.rs`, `usage.rs`, `developer.rs`, `hw_balance.rs` | 5 / 2,428 | Known Folders, file ACLs, DXCore/PDH counters, HKLM Developer Mode flag | 4.8, 4.14 |
| Worker inference | br-worker `inference/mod.rs`, `openvino.rs`, `dxgi.rs`, `winml_catalog.rs`, `onnx.rs` | 4+ / 2,269 | `LoadLibraryEx` flags, DirectML EP, Windows ML catalog, DXGI adapter LUIDs | 4.8 |
| Worker Windows OCR + TTS | br-worker `models/ocr/windows_ocr.rs`, `audio/bench_clip.rs` | 2 / 418 | WinRT `Media.Ocr`, `SpeechSynthesis` | drop |
| Worker transport | br-worker `protocol/agent_pipe.rs` | 1 / 465 | named pipe client | 4.7 |
| UI platform | br-ui `platform/window.rs`, `audio.rs`, `video.rs`, `clipboard.rs`, `events.rs`, `shell.rs`, `dev_mode.rs`, `fluent/tokens.rs`, `i18n.rs`, `motion.rs`, `agent/pipe.rs` | 13 / about 8,000 | `SetWindowDisplayAffinity` (`WDA_EXCLUDEFROMCAPTURE`), DWM dark frame, window placement, MF video playback, WASAPI playback, clipboard history exclusion, registry accent colour, `GetUserDefaultLocaleName` | 4.15 |
| Installer | br-installer (all) | 21 / 12,018 | Win32 wizard, registry (HKCU Uninstall, Run), shell links, TPM key delete, Authenticode tests | 4.16 |
| OS Integrity | br-osintegrity `win.rs` | 1 / 1,774 | registry, services, tasks, firewall, WMI reads | drop for 1.1.0 |
| Install integrity | br-core `install_integrity.rs`; br-integrity | 2 / 1,831 | file handles, message box | portable logic, new paths |

## 4. Linux equivalents per subsystem

### 4.1 Screen capture

**Windows today:** DXGI Desktop Duplication per monitor, borderless WGC fallback, GPU-resident frames feeding the keyframe pipeline and the replay ring (agents doc section 1; `capture/output_capture.rs`).

**Wayland:** the only portable path is the xdg-desktop-portal ScreenCast interface. The app calls `CreateSession`, `SelectSources` (types MONITOR=1, WINDOW=2, VIRTUAL=4; `multiple`; `cursor_mode`), `Start`, then `OpenPipeWireRemote` to get a PipeWire fd ([portal docs][portal-sc]). Relevant facts:

- **Consent is mandatory.** The desktop shows a picker. With interface version 4 (`persist_mode` = 2, `restore_token`) a grant can persist until revoked, and later sessions restore without a dialog. Tokens are single-use: each `Start` returns the next token, which must be stored ([portal docs][portal-sc]). Restore support arrived in xdg-desktop-portal 1.12.0, 2021-12-21 ([releases][portal-rel]).
- The backend may lower the persist mode; only `persist_mode` 2 lands in the permission store ([impl docs][portal-impl]).
- Restore can pick the wrong monitor in some cases ([portal #1371][portal-1371]); window grants are fragile (Hyprland restores by window class and can silently share a different window of the same class ([xdph #446][xdph-446]); COSMIC stores a never-reused toplevel id, so window grants do not survive restarts ([cosmic #276][cosmic-276])). **BetterRecall should only request MONITOR sources**, which avoids the window-identity problems.
- The stream carries `position`, `size`, `source_type`, `id` (v4), `mapping_id` (v5), `pipewire-serial` (v6) but **no window titles** ([portal docs][portal-sc]).
- Frames arrive over PipeWire as SHM or DMA-BUF buffers. PipeWire before 0.3.50 had screen-capture bugs (black frames, drops) per one guide ([botmonster][botmonster]); Ubuntu 22.04 ships 0.3.48 ([ubuntuupdates][pw-jammy]).

Backend support differs:

| Portal backend | ScreenCast | Restore tokens | Notes |
|---|---|---|---|
| xdg-desktop-portal-gnome | yes | yes ("Remember this selection") | grant stored per app id ([elementary #207 discussion][elem-207]) |
| xdg-desktop-portal-kde | yes | yes **(unverified for Plasma 5.27)** | |
| xdg-desktop-portal-wlr (Sway, river, labwc) | monitors; windows only from xdpw 0.8 with ext-image-copy-capture + toplevel capture source | **(unverified)** | ([xdpw source][xdpw-src], [deepwiki][xdpw-deepwiki]) |
| xdg-desktop-portal-hyprland | monitors, windows, regions | yes, opt-in checkbox or `allow_token_by_default` | ([Hyprland wiki][xdph-wiki]) |
| xdg-desktop-portal-cosmic | monitors, windows | monitor yes, window not across restarts | ([cosmic #276][cosmic-276]) |
| Pantheon (elementary) | yes | **no**: reports v3 | prompt on every agent start ([elementary #207][elem-207]) |
| xdg-desktop-portal-xapp (Cinnamon, partial MATE/Xfce) | **no** | n/a | PR #31 open, Wayland issues ([xapp PR 31][xapp-31], [ArchWiki][archwiki-portal]); Linux Mint Cinnamon Wayland cannot screen-share ([computingforgeeks][mint27]) |

**Direct Wayland protocols (no portal):** wlroots-family compositors expose `ext-image-copy-capture-v1` (+ `ext-image-capture-source-v1`) and the deprecated `wlr-screencopy` to ordinary clients. Output capture landed in wlroots 0.19 (Sway 1.11), toplevel capture in wlroots 0.20 ([wlr-utils compatibility][wlr-compat], [protocol table][wl-table]); Wayfire 0.11 added it in July 2026 ([Wayfire][wayfire-011]). These need no dialog, so on Sway/labwc/Wayfire BetterRecall could capture silently, like on Windows. GNOME and KWin do not expose them (portal only).

**X11:** whole-screen capture via MIT-SHM `XShmGetImage` on the root window or XComposite works without consent on every X11 desktop (Cinnamon, Xfce, MATE, i3, GNOME/KDE X11 sessions). This is standard Xlib/XCB behaviour **(no source fetched; X11 protocol design)**. Under Xwayland, X11 clients only see Xwayland windows, so X11 capture must not be used inside a Wayland session.

**Trend:** GNOME 50 removed the X11 session ([linuxmind][wl-2026]); KDE Plasma 6.8 is Wayland-only ([9to5linux][plasma68]); Ubuntu's desktop session is Wayland-only since 25.10 per a secondary source ([linuxmind][wl-2026]). Linux Mint still defaults to X11 in 22.x and plans to keep X11 default in Mint 23 ([Mint forum][mint-x11], [XDA][mint-xda]). So X11 is required for Mint/Xfce/MATE/i3 users and Wayland for current GNOME/KDE users. Both are needed.

### 4.2 Window identity, focus, titles, exclusion masks

**Windows today:** `EnumWindows` + DWM frame bounds + process image path feed `GuardrailPolicy::evaluate` and exclusion masks (`guardrails/window_inspector.rs`, `capture/capture_service.rs::masks`). The policy itself (`guardrails/policy.rs`: deny lists by process, path prefix, title pattern) is pure Rust and portable.

**X11:** EWMH gives everything needed: `_NET_ACTIVE_WINDOW`, `_NET_CLIENT_LIST_STACKING`, `_NET_WM_NAME`, `_NET_WM_PID`, `WM_CLASS`, `_NET_WM_STATE_FULLSCREEN`, geometry via `XGetGeometry`/`XTranslateCoordinates` ([EWMH spec][ewmh]). Exclusion masking can work exactly as on Windows.

**Wayland:** by design, clients cannot see other clients' windows. What exists per compositor:

| Compositor | Active window + title + app id | Geometry (for masks) | Fullscreen state | Mechanism |
|---|---|---|---|---|
| GNOME (Mutter) | only with a Shell extension; `Shell.Eval` disabled since GNOME 41 ([x-win][x-win]) | via extension | via extension | ship a read-only BetterRecall extension (pattern: [window-calls][window-calls], read-only [winreader][winreader]) |
| KDE Plasma (KWin) | KWin script loaded over D-Bus **(unverified API detail)** | yes, from script | yes | KWin scripting; Plasma 6.6+ also allows `excludeFromCapture` on BR windows ([KWin MR 8442][kwin-8442]) |
| Sway | `wlr-foreign-toplevel-management` (title, app_id, activated, fullscreen from v2) ([protocol][wlr-ftl]) | Sway IPC `get_tree` **(unverified)** | yes | protocol + IPC |
| Hyprland | foreign-toplevel or `hyprctl clients -j` **(unverified)** | yes | yes | Hyprland IPC |
| labwc, Wayfire, river | `wlr-foreign-toplevel` or `ext-foreign-toplevel-list` | no | wlr v2 only | protocol |
| COSMIC | `ext-foreign-toplevel-list` (id, title, app_id; no state) + `cosmic-toplevel-info` for state ([vicinae #2300][vicinae]) | no **(unverified)** | via cosmic protocol | protocol |

`ext-foreign-toplevel-list` carries no activated/fullscreen state ([vicinae #2300][vicinae]). None of the generic protocols carries window geometry, and none gives a PID; the process must be inferred from `app_id` (desktop-file id) or compositor IPC.

**Consequence for exclusion:** where geometry is unknown (labwc, river, COSMIC, GNOME without the extension), BetterRecall cannot black out an excluded window that is visible but not focused. Proposed fallbacks, in order: (a) drop the whole frame while an excluded app is focused (needs focus info only); (b) optional "strict" mode that pauses capture while any excluded process is running (process list from `/proc` is always available); (c) OCR + NER redaction still runs on every keyframe (`privacy/redactor.rs`), so text from an unmasked window is still redacted by category.

### 4.3 Accessibility text, password fields, private browsers

**Windows today:** UI Automation finds Chromium private-mode badges and address-bar sites (`guardrails/browser_badge.rs`) and password fields (`guardrails/password_probe.rs`).

**Linux:** AT-SPI2 over the accessibility D-Bus bus. Limits:

- Chromium and Electron expose web content over AT-SPI only with `ACCESSIBILITY_ENABLED=1` and `--force-renderer-accessibility`; without them they show only an application/frame skeleton ([ArchWiki Accessibility][archwiki-a11y], [xa11y quirks][xa11y]). BetterRecall should not change users' browser flags or global a11y settings, so UIA-style badge detection for Chromium is not available by default.
- Firefox private windows share the main window's `WM_CLASS`; the reliable signal is the title containing "Private Browsing" ([Arch forum][ff-wmclass], [i3 FAQ][i3-faq]). Chrome incognito title suffix: **(unverified)**.
- On Wayland the title is only available through the per-compositor providers above.

**Proposed private-browser detection:** layered heuristics: (1) window title patterns per browser (needs a title provider); (2) `/proc/<pid>/cmdline` flags such as `--incognito` / `--private-window` for the owning process when the PID is known (X11, Hyprland IPC); (3) AT-SPI badge lookup only when the browser already exposes a full tree. Expect lower recall than Windows; release notes must say so.

**Password fields:** AT-SPI role `ROLE_PASSWORD_TEXT` on the focused object, when the toolkit exposes it (GTK, Qt) **(unverified per toolkit)**. Treat as best effort.

### 4.4 Lock, session and idle events

`WTSRegisterSessionNotification` maps to systemd-logind: per-session `Lock`/`Unlock` signals and the `LockedHint` property ([logind D-Bus][logind]). GNOME sets `LockedHint` but does not send `Lock` when locking ([KeePassXC #13745][kpxc]); Hyprland and similar sessions may need a locker wrapper to set it ([keepassxc-unlock][kpxc-unlock]). BetterRecall should watch `LockedHint` on its own session object and treat "unknown" as "not locked". On X11 without logind integration, fall back to screensaver extension state **(unverified)**.

### 4.5 Secret storage (data key protection)

**Windows today** (`crypto/key_vault.rs`): data key sealed to the TPM storage hierarchy through TBS (`tpm_seal.rs`, raw TPM2 `Create`/`Load`/`Unseal` commands under SRK `0x81000001`), Argon2id passphrase, recovery code, DPAPI fallback; secure memory via `VirtualLock` + `CryptProtectMemory` (`crypto/secure_key.rs`).

| Windows piece | Linux option | Strength / limits |
|---|---|---|
| TPM seal via TBS | Same command bytes through `/dev/tpmrm0` (kernel resource manager). `tpm_seal.rs` command builders and parsers reuse as-is; only `Context::open/submit` change. tpm2-tss is optional. | Device is `tss`-group 0660 on typical distros; users are usually not members ([tpm2-abrmd #334][tpm-udev], [wolfTPM][wolftpm]). Needs a one-time packaged udev rule (`TAG+="uaccess"` for the seat user) or group membership. Same SRK question as Windows: the SRK at `0x81000001` may not exist on Linux, so create a primary key on the fly (`CreatePrimary`) **(design needed)**. |
| DPAPI fallback | Secret Service (libsecret, gnome-keyring, KWallet, oo7) | Any unsandboxed same-user process can read secrets while the keyring is unlocked ([ArchWiki][archwiki-keyring], [spec][ss-spec]). Weaker than DPAPI in practice (DPAPI is also same-user, so roughly equal), and not present on bare tiling WMs. |
| (none) | `systemd-creds --user` with TPM2 | `--user` encrypt/decrypt added in systemd 256 ([man page][sd-creds]); use from user services needs newer versions ([systemd #35877][sd-35877]). Ubuntu 24.04 ships 255 **(unverified)**, so not a baseline option. |
| (none) | kernel keyring | session-scoped, not persistent across reboots; usable to cache the unwrapped key for the session only. |
| Argon2id passphrase, recovery code | unchanged | portable today |
| `VirtualLock` | `mlock`/`mlock2`; `RLIMIT_MEMLOCK` limits apply **(unverified default)** | |
| `CryptProtectMemory` | no direct equal; `memfd_secret` (kernel 5.14+, may be disabled) **(unverified)** | best effort |
| WER off, dump protection | `prctl(PR_SET_DUMPABLE, 0)` blocks core dumps and same-user ptrace ([prctl][prctl]); Yama `ptrace_scope` adds more where enabled ([Yama][yama]) | good |

Proposed Linux unlock modes, mirroring Windows names: **TPM** (default when `/dev/tpmrm0` is usable), **Passphrase** (default otherwise; also the only mode under Flatpak without `--device=all`), **Keyring** (Secret Service wrap, shown with the same "weaker" notice as today's DPAPI fallback, `dpapi_fallback_notice`).

### 4.6 User presence (Windows Hello replacement)

`hello_interop.rs` uses `UserConsentVerifier::RequestVerificationForWindowAsync`: a yes/no answer, not a key release. The Linux equivalent is a polkit action with `auth_self` (or `auth_self_keep`) checked via `CheckAuthorization`; polkit runs PAM, so it honours whatever the user configured: password, fingerprint (`pam_fprintd`), smart card ([srelens #951][srelens]). Fingerprint in polkit prompts needs `pam_fprintd` in the polkit PAM stack (Debian/Ubuntu: `pam-auth-update`) ([singularity-polkit-agent][polkit-agent]). fprintd's own D-Bus API should not be trusted directly for authorisation ([fprintd docs][fprintd]).

Limits: (1) the `.policy` file must be installed under `/usr/share/polkit-1/actions/`, so it needs a system package (works for `.deb`/pacman, not for AppImage/Flatpak); (2) a polkit authentication agent must be running: GNOME, KDE, Cinnamon, MATE, Xfce, LXQt, Budgie and COSMIC ship one, tiling WM users must start one themselves **(unverified for each DE)**; (3) no TPM-bound biometric key. Fallback when polkit is not usable: the unlock password, as on Windows without Hello.

### 4.7 IPC and process management

| Windows | Linux |
|---|---|
| Named pipes `ui.SID`, public, `mcp.SID`, user-only SDDL, medium IL (`ipc/pipe_server.rs`) | Unix domain sockets in `$XDG_RUNTIME_DIR/betterrecall/` (dir 0700, owned by user; `$XDG_RUNTIME_DIR` is per-user tmpfs). |
| Peer image path + token check, PID reuse guard (`ipc/process_info.rs`) | `SO_PEERCRED` (uid/pid) plus `SO_PEERPIDFD` (kernel 6.5+) to pin the peer and avoid PID reuse races ([corsix][pidfd]); `readlink /proc/<pid>/exe` against the install path, then the existing signed integrity check (`install_integrity.rs`). Below 6.5, fall back to PID + start time from `/proc/<pid>/stat` (same idea as today's `StepClock`). |
| Worker pipe `worker.32hex` | `socketpair` inherited fd: no filesystem name at all. |
| Job Object kill-on-close (`worker/kill_on_close_job.rs`, `host/ui_tether.rs`) | `prctl(PR_SET_PDEATHSIG)` in child + pidfd polling in parent; optionally a systemd transient scope. |
| Named mutexes/events (`Local\BetterRecall.Agent`, setup lock, quit events) | `flock` on lock files in the runtime dir; quit/show signals as socket messages. |
| Local API owner PID via `GetExtendedTcpTable` (`ipc/local_api.rs`) | `/proc/net/tcp` + `/proc/<pid>/fd` inode scan, or `sock_diag` netlink **(design needed)**. |
| Gate outside-caller signer audit (Authenticode, `ipc/gate_callers.rs::signer_label`) | No executable signing on Linux. Replace with "owned by package X" (root-owned path under `/usr`, package database lookup) **(design needed)**. |

### 4.8 ML inference (worker)

| Windows backend | Linux | Notes |
|---|---|---|
| ONNX Runtime CPU (`ort` load-dynamic) | same, `libonnxruntime.so` | `inference/mod.rs::find_native_dll` and `load_native_library` are Windows-specific (DLL names, `SetDllDirectoryW`, `LOAD_LIBRARY_SEARCH_*`); need a Linux loader with `RTLD` flags and an rpath-like search limited to the install dir. |
| DirectML EP (any GPU) | **ONNX Runtime WebGPU EP** (Dawn over Vulkan), shipped as a plugin; needs `libvulkan.so.1` ([ORT WebGPU][ort-webgpu]). Device selection bug: the first session's GPU is reused for all ([ORT #33803][ort-33803]). | Closest "any vendor" replacement. |
| (none) | CUDA EP (NVIDIA proprietary driver) | large runtime (CUDA + cuDNN); optional download. |
| (none) | MIGraphX EP for AMD; ROCm EP removed in ORT 1.23 ([ORT ROCm][ort-rocm]) | consumer RDNA support not documented; low priority. |
| OpenVINO C API (Intel CPU/iGPU/NPU) + GenAI Whisper | same libraries for Linux | Intel NPU needs `intel/linux-npu-driver` (not in the OpenVINO package), minimum Ubuntu 22.04 + kernel 6.6 ([OpenVINO NPU][ov-npu]); current driver 1.38 targets Ubuntu 26.04 / kernel 7.0 ([linuxcompatible][npu-138]). iGPU needs the Intel compute runtime (OpenCL/Level Zero) **(unverified package names)**. |
| Windows ML AMD Experimental (`winml_catalog.rs`) | drop. AMD NPU on Linux: `amdxdna` mainline since 6.14 ([Phoronix][xdna-614]) but needs XRT + XDNA plugin; Ryzen AI 1.9 Linux supports XDNA2 only and mainline driver up to 6.17 lacks ioctls current userspace needs ([open-xdna FAQ][xdna-faq], [xdna deepwiki][xdna-dw]). | Not in 1.1.0. |
| Windows OCR (`models/ocr/windows_ocr.rs`) | drop; BR OCR (PaddleOCR via ORT/OV) already exists | |
| TTS bench clip (`audio/bench_clip.rs`, WinRT SpeechSynthesis) | ship a pre-recorded clip | |
| DXGI adapter enumeration (`inference/dxgi.rs`, `gpu_selection.rs`), PDH GPU counters (`br-contracts/src/usage.rs`) | DRM sysfs (`/sys/class/drm/card*/device`), Vulkan physical devices, NVML for NVIDIA, `fdinfo` per-process GPU usage **(design needed)** | GPU yield (`governance.gpuYield`) needs per-process GPU use; `fdinfo` support varies by driver. |
| EcoQoS, low memory priority (`hosting/power.rs`, worker priority) | `nice`, `ioprio_set`, `SCHED_IDLE`/`SCHED_BATCH`, cgroup v2 weights via systemd scope | |

### 4.9 Audio capture

WASAPI loopback (desktop) and process loopback (per app) map to PipeWire: record the default sink's monitor (`stream.capture.sink = true`), or link to an application's `Stream/Output/Audio` node by `object.serial` or `node.name` ([pw-record man][pw-record]). Per-app capture taps the app stream before mixing, but app volume changes apply to it, and apps that recreate streams break a fixed binding, so native `pipewire-rs` bindings with node tracking are needed ([pipewire-recorder][pw-recorder], [voice-harness #3][pw-harness]). PulseAudio-only systems (rare on targets) can use monitor sources via the PulseAudio API. AAC via Media Foundation has no free Linux equivalent shipped everywhere; Opus (libopus) is the natural Linux codec. The agents doc notes replay audio is AAC today; a per-platform codec in the replay container is acceptable.

### 4.10 Replay buffer and video encoders

The replay ring keeps encoded frames on the monitor GPU (`replay/*`, D3D11 + MF H.264/HEVC + oneVPL AV1). On Linux: PipeWire can deliver DMA-BUF frames; encode with VA-API (Intel/AMD Mesa) or NVENC, or oneVPL on Intel (libvpl exists on Linux **(unverified packaging)**). Software AV1 (SVT-AV1) is a fallback but CPU-heavy. This is a near-rewrite of the GPU path (about 5,900 lines). **Recommendation:** defer the replay buffer to 1.2, or ship 1.1.0 replay as "Experimental" on VA-API only.

AVIF (libavif + aom) and JPEG XL keyframe encoding are portable C libraries already built from source (`Scripts/build_codecs.sh`).

### 4.11 Notifications and tray

- **Notifications:** `org.freedesktop.Notifications` over D-Bus ([spec][notif-spec]) from the agent (e.g. with `zbus`). GPUI's Linux backend already wraps it for the UI via `notify-rust` (`gpui_ce_linux/src/linux/system_notifications.rs`). Under Flatpak, use the Notification portal.
- **Tray:** StatusNotifierItem over D-Bus ([SNI spec][sni-spec]). KDE, Cinnamon, Xfce, MATE, LXQt, Budgie panels and waybar/swaybar host it **(unverified per panel)**. Stock GNOME needs the AppIndicator extension; Ubuntu ships and enables it, Debian and Arch need it installed ([Aikido][tray-aikido], [Armbian PR][tray-armbian]). i3bar hosts only XEmbed tray icons **(unverified)**; a bridge like `snixembed` is needed. The tray must therefore be optional: Search/Lock/Pause must also be reachable from the CLI, global shortcuts and the main window.

### 4.12 Full-screen, Do Not Disturb, global hotkeys, power

- **Full screen (QUNS replacement, `scheduling/governance.rs`, `fullscreen.rs`):** X11 `_NET_WM_STATE_FULLSCREEN` on the active window ([EWMH][ewmh]); wlroots `wlr-foreign-toplevel` v2 fullscreen state ([protocol][wlr-ftl]); KWin script; GNOME extension; otherwise unknown. Optional extra signal: an app holding an idle inhibitor (`org.freedesktop.ScreenSaver.Inhibit` / portal Inhibit) usually means video or presentation **(unverified as a reliable signal)**.
- **Do Not Disturb:** no standard. KDE (and spec-following daemons) expose `Inhibited` on `org.freedesktop.Notifications`; GNOME stores it as inverted `org.gnome.desktop.notifications show-banners`; Xfce in xfconf `xfce4-notifyd /do-not-disturb`; dunst `paused`; mako modes ([GNOME Discourse][dnd-gnome], [portal discussion #1321][dnd-portal]). Implement a probe chain with short timeouts.
- **Global hotkeys (`RegisterHotKey`, 7 shortcuts):** GlobalShortcuts portal on KDE (5.27+), GNOME 48+, Hyprland; not on GNOME 46/47 (Ubuntu 24.04), xdg-desktop-portal-wlr, or (per one check) COSMIC ([portal spec][gs-portal], [xdph wiki][xdph-wiki]). X11: `XGrabKey`. Everywhere else: the user binds a desktop shortcut to `betterrecall show|lock|pause` (CLI over the public socket). The panic key keeps working through the same CLI path.
- **Power/battery:** UPower D-Bus (`OnBattery`) **(no source fetched)**.

### 4.13 Autostart

- XDG autostart: `~/.config/autostart/betterrecall.desktop` ([spec][autostart-spec]). Honoured by GNOME, KDE, Cinnamon, MATE, Xfce, LXQt, Budgie, COSMIC **(unverified for COSMIC)**; not by bare Sway/Hyprland/i3 unless the user runs a generator such as `dex` or uses systemd's XDG autostart generator **(unverified)**.
- systemd user unit `betterrecall-agent.service` with `WantedBy=graphical-session.target`, where the session reaches that target (GNOME, KDE). A unit also allows hardening directives.
- Flatpak: Background portal `RequestBackground(autostart=true)`; omitting `autostart` deletes an existing entry ([Background portal][bg-portal], [teams-for-linux #2936][teams-2936]).
- Tiling WMs: document `exec-once` (Hyprland) / `exec` (Sway, i3).

### 4.14 Paths, settings, logs

`%LOCALAPPDATA%\BetterRecall` maps to `$XDG_DATA_HOME/betterrecall` (data, keys, store), `$XDG_STATE_HOME/betterrecall` (logs), `$XDG_CACHE_HOME/betterrecall` (run cache, compile caches), install under `/usr/lib/betterrecall` (packages) or `~/.local/lib/betterrecall` (AppImage extract **(design needed)**). File ACLs (`br-contracts/src/layout.rs`) become `0700` directories and `0600` files, with `O_NOFOLLOW` where the Windows code guards against junctions. Developer Mode's HKLM flag (`br-contracts/src/developer.rs`) needs a root-owned file such as `/etc/betterrecall/developer-mode`, written through a polkit-authorised helper **(design needed)**.

### 4.15 UI (GPUI) on Linux

`gpui_ce_linux-0.3.0` (in the cargo registry; `gpui_ce_platform` pulls it in on Linux with `wayland` and `x11` features, which `gpui-ce` enables by default per `rust/vendor/gpui-ce/Cargo.toml`) contains: Wayland client with `xdg-activation`, `xdg-decoration`, `wp-fractional-scale`, `zwlr-layer-shell`, KDE blur, `zwp-text-input-v3` IME; X11 client with XIM; portal integration; XDG notifications; headless mode. GPUI picks Wayland when `WAYLAND_DISPLAY` is set, else X11, and does not fall back if the chosen display fails ([GPUI docs][gpui-linux]).

Known issues: GNOME `text-scaling-factor` ignored ([Zed #66824][zed-66824]); X11 scale guessed from RandR DPI without `Xft.dpi` ([Ardia #7170][ardia-7170]); X11 min window size not scaled, fixed upstream in gpui-ce PR #27 ([gpui-ce #27][gpuice-27]); AT-SPI registration inside Flatpak fixed in PR #13 ([gpui-ce #13][gpuice-13]). The vendored text-wrap patch (`rust/vendor/gpui-ce/PATCHES.md`) must be carried for Linux too.

`br-ui/src/platform` work items:

| Windows function (`platform/window.rs` etc.) | Linux |
|---|---|
| `apply_display_affinity` (`WDA_EXCLUDEFROMCAPTURE`) | No generic Wayland/X11 equivalent. KWin 6.6+: set `excludeFromCapture` from a KWin script ([OSTechNix][ostechnix-66]). Mitigation on Wayland: other apps need portal consent to capture. X11: none. BetterRecall's own capture masks its own windows (geometry known to itself). |
| `center_launcher_on_cursor_monitor`, clamp to work area, topmost | Wayland clients cannot position toplevels. Use `wlr-layer-shell` (supported in gpui_linux; available on KDE, wlroots, COSMIC; not GNOME) for the launcher; GNOME gets a normal centred window. X11: EWMH positioning works. |
| `set_dark_frame` (DWM) | client-side decorations drawn by br-ui (GNOME has no server-side decorations); portal Settings `color-scheme` + `accent-color` for theme. |
| MF video player (`platform/video.rs`) | GStreamer or FFmpeg (libav*) decode of the encrypted clip stream; VA-API where present **(design needed)**. |
| WASAPI playback (`platform/audio.rs`) | PipeWire/PulseAudio output (e.g. `cpal`). |
| Clipboard with history/cloud exclusion (`platform/clipboard.rs`) | GPUI clipboard; KDE Klipper honours `x-kde-passwordManagerHint` **(unverified)**; others have no equivalent. |
| Shell open (`platform/shell.rs`) | `xdg-open` / OpenURI portal. |
| Locale (`i18n.rs`) | `LANG`/`LC_*`, portal Settings. |
| Fonts | Segoe UI Variable is not redistributable **(unverified licence detail)**; the br-ui WinUI parity rule needs a Linux font decision (Section 9). |

### 4.16 Packaging, updates, signing

| Format | Covers | Capture/IPC impact | Updates | Signing |
|---|---|---|---|---|
| `.deb` in an own apt repo | Debian, Ubuntu + flavours, Mint, Pop!_OS, elementary, Zorin | none: full host access; can install udev rule (TPM), polkit action, GNOME extension, systemd user unit | apt | repo `Release` signed with GPG, users add key under `/etc/apt/keyrings` and `Signed-By` in a deb822 `.sources` file ([safeguard][apt-signedby], [debian.club][deb822]) |
| PKGBUILD in AUR (`betterrecall-bin`) | Arch, Manjaro, EndeavourOS, CachyOS | same as deb | AUR helper / pacman | sha256 sums; optional `validpgpkeys` ([Tauri AUR guide][tauri-aur]) |
| AppImage | everything else (incl. Fedora/openSUSE as a courtesy) | cannot install polkit action, udev rule or extension: TPM and polkit presence unavailable unless the user runs an optional "integrate" step with sudo | in-app updater using the existing signed `update.json` + `br-trust` chain | existing ML-DSA/Ed25519 release signatures; must use the static fuse3 type2 runtime since Ubuntu 22.04+ lacks libfuse2 ([freedom-browser #564][appimage-fuse]) |
| Flatpak (Flathub) | all, sandboxed | ScreenCast portal works; capture via direct Wayland protocols does not; TPM needs `--device=all`; no polkit action install; AT-SPI only via filtered proxy ([open-computer-use #66][flatpak-a11y]); network is all-or-nothing per app ([sandbox permissions][flatpak-perms]) | Flathub | Flathub signs; host-escape permissions such as `org.freedesktop.Flatpak` get reviewer pushback for non-terminal apps ([itsfoss][flathub-review], [rustdesk #1537][rustdesk-1537]) |

Notes:
- The current updater (`host/update.rs`) downloads and runs the Windows installer `/S`. On deb/AUR the in-app updater must switch to "check and notify" and leave installation to the package manager (also avoids fighting it). AppImage keeps self-update.
- Ubuntu 24.04 restricts unprivileged user namespaces through AppArmor (`kernel.apparmor_restrict_unprivileged_userns=1`), which breaks bwrap-style sandboxes without a profile ([sandbox-runtime #74][userns-74], [himiko][userns-himiko]). This rules out a namespace-based worker sandbox as a default; seccomp and Landlock do not need user namespaces.
- `br-installer` (Win32 wizard, registry, shortcuts) does not port. Its HW check logic (`hwcheck/`) and edition selection (`edition.rs`) should move into a shared crate and run at first start on Linux.

### 4.17 No-network guarantee enforcement

Today the guarantee is application policy: no sockets unless the user enables cloud AI, downloads, updates, Gate HTTP/webhooks, Home Assistant or the localhost API (agents doc 2.6; `notices.rs` reasons `i`, `l`, `s`). On Linux it can be kernel-enforced:

| Layer | Mechanism | Availability |
|---|---|---|
| Worker | seccomp filter: deny `socket(AF_INET/AF_INET6/AF_PACKET/AF_NETLINK...)`, allow `AF_UNIX` ([seccomp(2)][seccomp]); set with `no_new_privs` | all target kernels, unprivileged. The worker never needs network on Linux (WinML catalog download is Windows-only). |
| Worker (extra) | Landlock ABI 4: handle `CONNECT_TCP`/`BIND_TCP` with no allowed ports ([kernel docs][landlock], [landlock.io][landlock-news]) | kernel 6.7+ (Debian 12 GA kernel 6.1 lacks it; Ubuntu 24.04 6.8 has it) **(kernel versions unverified)**. TCP only; UDP untouched. |
| Agent | split network work (model downloads, update checks, cloud AI) into a short-lived `br-net` helper started only after user action; the agent itself starts with seccomp denying inet sockets whenever the guarantee is on. Toggling a network feature restarts the agent (seccomp cannot be relaxed) **(design proposal)** | all kernels |
| Localhost API | needs `AF_INET` loopback, so it ends the kernel-level guarantee for the agent; matches today's reason `l` | |
| Flatpak | no `--share=network` = no network at all ([flatpak docs][flatpak-perms]); but downloads and updates then need a separate path | Flatpak only |

UI should show "enforced by the kernel" only when the filters were actually installed, verified from `/proc/self/status` (`Seccomp:` line) **(design proposal)**.

## 5. Desktop and compositor matrix, version floors

### 5.1 Per desktop

Legend: **Full** = parity with Windows except own-window capture protection; **Degraded** = capture works, some privacy signals missing; **No capture** = Wayland session with no usable ScreenCast path.

| Desktop / session | Capture path | Consent | Active window + title | Exclusion masks | Full screen | DND | Tray | Global hotkeys | Presence prompt | Verdict |
|---|---|---|---|---|---|---|---|---|---|---|
| GNOME 46 to 50, Wayland (Ubuntu 24.04+, Debian 13, Arch, Zorin 18 **(unverified)**) | portal | once (restore token) | BR Shell extension | with extension | with extension | `show-banners` | Ubuntu yes; Debian/Arch need AppIndicator ext | GNOME 48+: portal; 46/47: user shortcut to CLI | polkit (built-in agent) | Full with extension, Degraded without |
| GNOME on X11 (Ubuntu 22.04 NVIDIA default ([Phoronix][u2204-nv]), Debian 12, up to GNOME 48/49) | X11 SHM | none | EWMH | yes | EWMH | `show-banners` | as above | XGrabKey | polkit | Full |
| KDE Plasma 6 Wayland (Kubuntu 24.04+, Arch family, Debian 13) | portal | once | KWin script | KWin script | KWin script | `Inhibited` | native | portal | polkit | Full; own windows hidden from all capture on 6.6+ |
| KDE Plasma 5.27 / 6.0 to 6.7 X11 (Debian 12, Kubuntu 22.04 has 5.24 **(unverified)**) | X11 SHM | none | EWMH | yes | EWMH | `Inhibited` | native | XGrabKey | polkit | Full |
| Cinnamon X11 (Mint 22 default, Mint 23 default) | X11 SHM | none | EWMH | yes | EWMH | **(unverified key)** | native | XGrabKey | polkit | Full |
| Cinnamon Wayland (Mint 22 experimental, Mint 23) | none (xapp has no ScreenCast) | n/a | n/a | n/a | n/a | n/a | n/a | n/a | n/a | No capture: tell user to pick the X11 session |
| Xfce 4.18/4.20 X11 | X11 SHM | none | EWMH | yes | EWMH | xfconf | native | XGrabKey | polkit | Full |
| Xfce Wayland (experimental) | via underlying compositor (labwc/wayfire) | | | | | | | | | treat as wlroots row; not tested |
| MATE X11 | X11 SHM | none | EWMH | yes | EWMH | **(unverified)** | native | XGrabKey | polkit | Full |
| LXQt X11 / LXQt Wayland (labwc, kwin_wayland, ...) | X11 SHM / compositor row | | | | | | | | | follows compositor |
| Budgie X11 / Budgie Wayland **(unverified compositor)** | X11 SHM / compositor row | | | | | | | | | follows compositor |
| COSMIC (Pop!_OS 24.04) | portal (or direct ext-image-copy-capture **(unverified)**) | once for monitors | ext-foreign-toplevel-list + cosmic-toplevel-info | no geometry **(unverified)** | cosmic protocol | **(unverified)** | **(unverified)** | not available (one check) | polkit | Degraded |
| elementary OS 8 (Pantheon) Wayland | portal v3 | **every agent start** | **(unverified)** | no | **(unverified)** | **(unverified)** | **(unverified)** | user shortcut | polkit | Degraded; X11 session Full |
| Sway 1.11+ | direct ext-image-copy-capture / wlr-screencopy, or xdpw | none (direct) | wlr-foreign-toplevel | Sway IPC geometry **(unverified)** | wlr v2 | mako/dunst/swaync probes | swaybar/waybar | user `bindsym` to CLI | user-run polkit agent | Full-ish |
| Hyprland | direct screencopy or xdph | none (direct) / once | Hyprland IPC **(unverified)** | IPC geometry | IPC | daemon probes | waybar | portal (xdph) | user-run agent | Full-ish |
| labwc, Wayfire, river | direct protocols | none | foreign-toplevel | no | wlr v2 where offered | daemon probes | panel-dependent | user shortcut | user-run agent | Degraded |
| i3 (X11) | X11 SHM | none | EWMH | yes | EWMH | dunst probe | XEmbed only, needs bridge **(unverified)** | XGrabKey | user-run agent | Full |

### 5.2 Version floors

| Component | Floor | Why | Distro reference |
|---|---|---|---|
| glibc | **2.35** (build on Ubuntu 22.04 or a 2.35 sysroot) | oldest target userland | Ubuntu 22.04 2.35, Debian 12 2.36, Ubuntu 24.04 2.39, Debian 13 2.41 ([version map][glibc-map], [Repology][glibc-repology]) |
| xdg-desktop-portal | **1.12** for restore tokens; recommend **1.16+** | ScreenCast v4 since 1.12 ([releases][portal-rel]) | Ubuntu 22.04 1.14.x, Ubuntu 24.04 1.18.4 ([mirror][portal-mirror]) |
| PipeWire | hard floor 0.3.48 (Ubuntu 22.04); recommend **0.3.65+**, ideally 1.0+ | <0.3.50 capture bugs reported ([botmonster][botmonster]) | Ubuntu 22.04 0.3.48 ([ubuntuupdates][pw-jammy]), Debian 12 0.3.65 ([linuxgenie][pw-deb12]), Ubuntu 24.04 1.0.5 ([launchpad][pw-launchpad]) |
| Kernel | 5.15 minimum; 6.5 for `SO_PEERPIDFD`; 6.7 for Landlock network | Section 4.7, 4.17 | features detected at runtime, never required |
| systemd | none required; 256+ unlocks `systemd-creds --user` | Section 4.5 | |
| Vulkan loader | `libvulkan.so.1` for WebGPU EP | ([ORT WebGPU][ort-webgpu]) | |
| Intel NPU | kernel 6.6 + linux-npu-driver | ([OpenVINO NPU][ov-npu]) | optional |
| GNOME | 46 for the BR extension baseline (extension API changes per release **(unverified)**) | | |
| KDE | Plasma 5.27 (Debian 12); 6.6 for own-window capture exclusion | ([KWin MR][kwin-8442]) | |

**Proposed support tiers for 1.1.0:**
- **Tier 1 (tested every release):** Ubuntu 24.04 LTS and 26.04 LTS GNOME Wayland, Kubuntu 24.04+/Arch KDE Plasma 6 Wayland, Linux Mint 22.x Cinnamon X11, Debian 13 GNOME, Arch/CachyOS current (KDE, GNOME, Hyprland).
- **Tier 2 (smoke-tested):** Debian 12, Ubuntu 22.04 (X11 and Wayland), Xfce, MATE, Pop!_OS COSMIC, Sway, i3, elementary OS, Zorin, Manjaro, EndeavourOS.
- **Tier 3 (should run, not tested):** everything else in the target list; Fedora/openSUSE via AppImage.

## 6. Assessment

### 6.1 Ports cleanly (recompile, small path changes)

- `br-core` store, search, vector index, export, settings store, settings guard logic, privacy log, Recall Gate engine, cloud AI providers (`provider_http.rs` uses `ureq` + native-tls, which uses OpenSSL on Linux).
- `br-agent` privacy policy and redaction (`guardrails/policy.rs`, `privacy/*`), keyframe change detection (`change_gate.rs`, `dhash.rs`), AVIF/JXL codecs, scheduling logic, perf modes, storage guard logic, MCP approval logic, Gate rules.
- `br-worker` model pipelines (embedding, NSFW, NER, OCR via ORT/OV, Whisper via GenAI, VAD, tokenizer), protocol loop, bench logic.
- `br-contracts` types, `br-trust`, `br-sign`, `br-fetch` (download logic), `br-integrity` (manifest logic), `br-mcp` server role, `br-mcp-clients` (needs Linux client config paths), `br-cli`.

### 6.2 Needs a new Linux backend

Capture (portal + PipeWire, direct Wayland, X11), window info providers (X11, wlroots, KWin script, GNOME extension, Hyprland/Sway IPC, COSMIC), AT-SPI probes, logind session events, TPM transport, Secret Service wrap, polkit presence, Unix socket IPC + peer checks, process supervision, notifications, SNI tray, global shortcuts (portal/X11/CLI), autostart, DND/fullscreen probes, PipeWire audio, VA-API/NVENC replay, worker native loader + WebGPU EP, GPU usage counters, br-ui platform module, packaging + updater mode, kernel no-network filters.

### 6.3 Cannot match the Windows promises

Be explicit in release notes:

1. **Own windows hidden from other apps' screen capture (`security.excludeOwnWindows`):** impossible on GNOME Wayland and on X11; KDE Plasma 6.6+ only through a KWin script. On Wayland, other apps need portal consent, which is a partial substitute; on X11 any app can screenshot BetterRecall.
2. **Excluded windows masked while visible but not focused:** impossible on Wayland compositors that expose no geometry (GNOME without the BR extension, labwc, river, COSMIC). Fallbacks: frame drop on focus, strict mode, OCR redaction.
3. **Zero-prompt capture start:** impossible on GNOME/KDE/COSMIC/Pantheon Wayland; at least one consent dialog, and every start on Pantheon (portal v3). Revoking the grant in desktop settings silently stops capture: the agent must detect and alert (fallback alert rule).
4. **Capture on Cinnamon Wayland (and Xfce Wayland):** not possible today (no ScreenCast backend).
5. **Private-browser detection quality:** lower; Chromium does not expose its UI over AT-SPI without flags.
6. **Biometric-gated key release:** none (polkit is a yes/no gate, as Hello is today, but there is no fingerprint-bound TPM key).
7. **Fallback secret store strength:** Secret Service is readable by any same-user process while unlocked; bare tiling WMs may have none.
8. **Isolation from same-user processes on X11:** X11 lets any client read input and pixels of others; Windows UIPI-style separation does not exist there.
9. **Windows-only features:** OS Integrity checks, Windows OCR, WinML AMD, WGC borderless, Developer Mode HKLM flag, Authenticode signer audit: drop or redesign.

### 6.4 Proposed product decisions for 1.1.0

1. **Both sessions, capture priority order:** direct Wayland protocols where the compositor offers them (wlroots family, Hyprland) → portal ScreenCast (MONITOR only, `persist_mode` 2) → X11 SHM when `WAYLAND_DISPLAY` is unset. Refuse X11 capture under Xwayland.
2. **Ship a small read-only GNOME Shell extension** in the `.deb`/AUR package to provide focused window, title, app id, PID, frame rects and fullscreen state over a private D-Bus name, with peer checks on the agent side. Without it, GNOME runs Degraded and says so.
3. **Ship a KWin script** loaded at agent start (focus, geometry, fullscreen; set `excludeFromCapture` on BR windows on 6.6+).
4. **Minimum feature set for 1.1.0:** capture + keyframes + OCR/NER redaction + search + timeline UI + lock/unlock (TPM or passphrase, polkit presence) + exclusions (best available per desktop) + notifications + tray when available + CLI + MCP + Recall Gate (local actions only at first) + kernel-enforced no-network for the worker.
5. **Defer to 1.2:** replay buffer, per-app audio (desktop audio + mic transcript possibly in 1.1.0 if time allows), AMD NPU, Flatpak, OS Integrity equivalent, Gate pipe actions to other apps.
6. **Packages:** `.deb` + own apt repo, AUR `betterrecall-bin`, AppImage. Flatpak later, possibly as a "network-free" edition with bundled models.
7. **x86_64 only** (ARM is unsupported on Windows too).

### 6.5 Fedora / openSUSE note

Out of scope. The AppImage should run on them; their SELinux (Fedora) and AppArmor (openSUSE) defaults, `tss` group handling and package names differ and are untested.

## 7. Proposed architecture

### 7.1 Crate layout

```
rust/crates/
  br-platform/            new: traits only + shared types (no OS deps)
  br-platform-windows/    new: moved Win32/WinRT code (from br-agent/core/contracts/ui/worker)
  br-platform-linux/      new: Linux backends; features: x11, wayland, portal, pipewire, atspi, tpm, polkit, secret-service
  br-capture-linux/       optional split if capture backends get large (portal, wl-direct, x11)
  br-agent, br-core, br-worker, br-ui, br-contracts   depend on br-platform; pick impl via cfg(target_os)
  br-installer            Windows only (cfg-gated at workspace level)
  br-osintegrity          Windows only
  packaging/linux/        new (not a crate): debian/, PKGBUILD, AppImage recipe, udev rule, polkit .policy, GNOME extension, KWin script, systemd units
```

Rules: every `windows` dependency becomes `[target.'cfg(windows)'.dependencies]`; Linux deps are `[target.'cfg(target_os = "linux")'.dependencies]`; portable crates must build with `cargo check --target x86_64-unknown-linux-gnu` in CI from phase 0 on.

### 7.2 Traits per subsystem

| Trait (in `br-platform`) | Replaces / wraps | Seam today |
|---|---|---|
| `FrameSource` (monitors, frames as CPU or GPU buffers, rotation, cursor) | DXGI/WGC in `capture/output_capture.rs` | partial: `CaptureSubsystem` (`seams.rs`) sits above it; the frame layer is concrete |
| `WindowInfoProvider` (focused window, list with optional geometry, title, app id, pid, fullscreen; capability flags) | `guardrails/window_inspector.rs`, `scheduling/fullscreen.rs` | **must be cut**; `GuardrailPolicy` already takes a `WindowInfo` struct, which helps |
| `AccessibilityProbe` (password field focused, browser private badge, address bar site) | UIA in `browser_badge.rs`, `password_probe.rs` | **must be cut**; `BadgeResult` exists |
| `SessionEvents` (lock/unlock, logoff, foreground change, display change) | `host/message_window.rs` | **must be cut** (monolith with tray + hotkeys) |
| `Tray`, `Notifier`, `GlobalShortcuts` | `message_window.rs`, `agent_host.rs::notify` | **must be cut**; notification gate logic stays shared |
| `QuietState` (fullscreen, DND) | QUNS in `governance.rs` | must be cut |
| `TpmProvider`, `DpapiProvider` → rename `WrapProvider`, `HelloProvider` → `PresenceProvider` | `crypto/key_vault.rs` | **exists**; signatures carry `hwnd: isize` (change to an opaque parent-window token) and `i32` HRESULT errors (map Linux errno) |
| `SecureMemory` (lock, protect, zeroize) | `crypto/secure_key.rs`, `win32.rs` | small cut |
| `IpcListener`/`IpcStream`/`PeerInfo` | `ipc/pipe_server.rs`, `pipe_stream.rs`, `process_info.rs` | **must be cut**; worker side already has `WorkerStream`, `PipeIo` |
| `ChildSupervisor` (spawn, kill-on-close, priority, memory/CPU class) | `kill_on_close_job.rs`, `ui_tether.rs`, worker priority | `WorkerLauncher` exists for the worker |
| `InstanceLock`, `Signal` | named mutexes/events | must be cut |
| `AudioSource` | WASAPI | **exists** as `CaptureStream` (`audio/wasapi.rs`) |
| `VideoEncoder` | MF/oneVPL | **exists** (`replay/video_encoders.rs`) |
| `NativeLibLoader` | `inference/mod.rs::find_native_dll`, `load_native_library`, `br-core/src/native_dll.rs`, `codecs/vpl.rs` | small cut |
| `IInferenceBackend` | ORT/OV | **exists** |
| `HardwareProbe`, `GpuUsage`, `PowerState` | `hardware_probe.rs`, `usage.rs`, `gpu_apps.rs`, `power.rs` | must be cut |
| `Paths`, `FileSecurity` | `br-contracts/src/layout.rs` | must be cut |
| `Autostart`, `Updater mode` | `host/shell.rs`, `host/update.rs` | must be cut |
| `NetworkLockdown` (install filters, report state) | new | new |
| UI: `WindowPlatform` (affinity, placement, theme, decorations), `MediaPlayer`, `AudioOut`, `ClipboardSink`, `ShellOpen` | `br-ui/src/platform/*` | cfg modules exist but no trait; add a Linux module with the same function set first, trait later |

### 7.3 Process model on Linux

Same three processes plus one helper: `betterrecall-agent` (user, systemd user unit or XDG autostart), `betterrecall-worker` (child over `socketpair`, seccomp no-network, `SCHED_BATCH`/nice), `betterrecall-ui` (GPUI, on demand, connects to `$XDG_RUNTIME_DIR/betterrecall/ui.sock`), and `br-net` (short-lived, only for user-started downloads/updates/cloud calls; proposal). MCP relay/server and CLI use the public/MCP sockets.

### 7.4 Capture flow on Wayland (portal)

```mermaid
flowchart LR
  A[agent start] --> B{restore token stored?}
  B -- yes --> C[SelectSources MONITOR, multiple, persist_mode 2, restore_token]
  B -- no --> D[first-run screen explains the system dialog] --> C
  C --> E[Start: user picks or silent restore]
  E -- new token --> F[(store token encrypted with data key)]
  E --> G[OpenPipeWireRemote fd]
  G --> H[PipeWire streams per monitor, DMA-BUF or SHM]
  H --> I[change gate / keyframe pipeline]
  J[WindowInfoProvider] --> K[GuardrailPolicy] --> I
  I --> L[worker OCR + NER redaction] --> M[(encrypted store)]
  E -- denied or revoked --> N[pause + alert banner + log]
```

## 8. Phases, effort, risks

Effort in person-weeks for one experienced developer, agent-assisted; ranges reflect unknowns.

| Phase | Content | Effort |
|---|---|---|
| P0 Build on Linux | cfg-gate `windows` deps; move Win code under `platform::windows`; stub Linux modules returning "unsupported"; Linux CI (`cargo check`, portable tests); Linux paths | 3 to 5 |
| P1 Platform core | `br-platform` traits; Linux: paths, IPC sockets + peer checks, instance lock, supervision, logging, secure memory, logind events, autostart, notifications | 6 to 8 |
| P2 Keys and presence | TPM transport (`/dev/tpmrm0`, primary key creation), Secret Service wrap, polkit action + presence, unlock UI flows, migration rules | 3 to 4 |
| P3 Worker | Linux native loader, ORT CPU/CUDA/WebGPU, OpenVINO CPU/GPU/NPU, GenAI Whisper, device selection without DXGI, seccomp/Landlock lockdown, bench clip | 3 to 5 |
| P4 Capture | portal ScreenCast + restore tokens, PipeWire frames, direct ext-image-copy-capture/wlr-screencopy, X11 SHM, monitor mapping/HiDPI, revoke detection | 7 to 9 |
| P5 Window info + guardrails | providers: X11, wlr-foreign-toplevel, Sway/Hyprland IPC, KWin script, GNOME extension, COSMIC; masks; strict mode; AT-SPI probes; private-browser heuristics; fullscreen + DND probes | 6 to 8 |
| P6 UI | br-ui Linux platform: decorations, theme, launcher (layer-shell), tray (SNI) in agent, global shortcuts, video/audio playback, clipboard, fonts, KWin exclusion of own windows | 5 to 7 |
| P7 Audio (desktop + mic) | PipeWire capture, Opus, speech pipeline reuse | 2 to 3 |
| P8 Packaging + updates | deb + apt repo, PKGBUILD/AUR, AppImage static runtime, postinst (udev, polkit, extension, units), updater notify mode, uninstall cleanup, integrity manifest for Linux paths | 3 to 5 |
| P9 Test matrix + docs | VMs + real hardware across Tier 1/2, release notes with explicit limits, user guide | 4 to 6 |
| (deferred) Replay | VA-API/NVENC encoders, DMA-BUF ring | 5 to 7 |
| (deferred) Per-app audio | PipeWire node tracking | 2 to 3 |
| **Total 1.1.0** | P0 to P9 | **42 to 60** |

### 8.1 Risks

| Risk | Impact | Mitigation |
|---|---|---|
| Portal behaviour differs per backend (tokens, multi-monitor, revoke) | capture silently stops or asks repeatedly | MONITOR-only, token health check at start, alert rule, per-backend test |
| GNOME extension API changes each release | GNOME Degraded after upgrades | keep extension tiny; CI against GNOME releases; Degraded mode must stay safe |
| Wayland protocol churn (wlr-screencopy deprecated, ext protocols staging) | broken capture on wlroots updates | capability detection at runtime, portal fallback |
| GPUI Linux maturity (scaling, IME, decorations) | UI defects | budget in P6; upstream fixes to gpui-ce |
| TPM access needs root setup | TPM mode unavailable for AppImage users | passphrase default there; clear UI |
| Test matrix explosion | regressions on untested desktops | tiers; community testers on Tier 3 |
| Privacy promise mismatch | user trust | per-desktop capability report in UI (what is protected here) |
| Distro packaging policies (Debian/Ubuntu official repos) | none for own repo; matters only if upstreaming | own repo first |
| AGPL + bundled native libs (ORT, OpenVINO, codecs) licence notices on Linux | compliance | reuse `native_deps.py` notice handling |
| Maintenance load of two platforms | slows Windows 1.x | P0 discipline: portable crates stay platform-free |

## 9. Open questions for the user

Deferred: the user decides these after 1.0.0 ships (2026-12-21).

1. **Replay buffer and per-app audio in 1.1.0 or 1.2?** Recommendation: defer both.
2. **GNOME extension:** acceptable to ship and auto-enable a BetterRecall GNOME Shell extension from the package (needs user consent; GNOME may require logout on Wayland to load new extensions **(unverified)**)?
3. **Fonts and WinUI parity on Linux:** keep the Windows 11 look with an open font (e.g. Inter/Noto) or adopt native-looking defaults (Adwaita/Breeze accent, system font)?
4. **Flatpak:** skip for 1.1.0? Interest in a later "kernel-enforced offline" Flatpak edition with models bundled as an extension?
5. **TPM setup:** OK for the `.deb`/PKGBUILD to install a udev rule giving the active seat user access to `/dev/tpmrm0`? (Security trade-off: any process of that user can use the TPM.)
6. **Agent network split:** accept the `br-net` helper + agent restart when toggling network features, to make the no-network guarantee kernel-enforced?
7. **Strict mode wording:** pause capture while an excluded app is running when the desktop cannot report window positions: opt-in or default on Degraded desktops?
8. **Ubuntu 22.04 / Debian 12:** Tier 2 (smoke-tested) acceptable, given PipeWire 0.3.48/0.3.65 and older portals?
9. **Test hardware:** a Linux test PC (or dual-boot Optiplex) plus which GPUs (Intel iGPU, NVIDIA, AMD) for Tier 1?
10. **Recall Gate on Linux:** which actions matter (file, HTTP, Home Assistant are portable; pipe actions to other apps and process launching need Linux semantics)?
11. **OS Integrity:** drop on Linux, or plan a Linux equivalent (persistence locations like systemd user units, autostart, `LD_PRELOAD`, PAM modules) for a later release?

## 10. Sources

Every reference label used above, with its URL:

- `portal-sc`: <https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html>
- `portal-impl`: <https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.impl.portal.ScreenCast.html>
- `portal-rel`: <https://github.com/flatpak/xdg-desktop-portal/releases>
- `portal-1371`: <https://github.com/flatpak/xdg-desktop-portal/issues/1371>
- `elem-207`: <https://github.com/elementary/portals/issues/207>
- `xdph-wiki`: <https://wiki.hypr.land/hypr-ecosystem/user/xdg-desktop-portal-hyprland/>
- `xdph-446`: <https://github.com/hyprwm/xdg-desktop-portal-hyprland/issues/446>
- `cosmic-276`: <https://github.com/pop-os/xdg-desktop-portal-cosmic/issues/276>
- `xdpw-src`: <https://github.com/emersion/xdg-desktop-portal-wlr/blob/master/src/screencast/wlr_screencast.c>
- `xdpw-deepwiki`: <https://deepwiki.com/emersion/xdg-desktop-portal-wlr/3.3-capture-backends>
- `xapp-31`: <https://github.com/linuxmint/xdg-desktop-portal-xapp/pull/31>
- `archwiki-portal`: <https://wiki.archlinux.org/title/XDG_Desktop_Portal>
- `mint27`: <https://computingforgeeks.com/cinnamon-wayland-linux-mint/>
- `wlr-compat`: <https://github.com/sjourdois/wlr-utils/blob/main/COMPATIBILITY.md>
- `wl-table`: <https://absurdlysuspicious.github.io/wayland-protocols-table/>
- `wayfire-011`: <https://wayfire.org/2026/07/24/Wayfire-0-11.html>
- `botmonster`: <https://botmonster.com/self-hosting/wayland-screen-sharing-fix-video-calls-linux/>
- `pw-jammy`: <https://www.ubuntuupdates.org/package/core/jammy/main/updates/pipewire>
- `pw-launchpad`: <https://launchpad.net/ubuntu/+source/pipewire>
- `pw-deb12`: <https://linuxgenie.net/install-pipewire-debian-12/>
- `portal-mirror`: <https://plug-mirror.rcac.purdue.edu/ubuntu-ports/pool/main/x/xdg-desktop-portal>
- `wl-2026`: <https://linuxmind.dev/2026/12/18/wayland-vs-x11-2026-when-to-switch/>
- `plasma68`: <https://9to5linux.com/kde-plasma-6-8-desktop-environment-to-drop-the-x11-session-and-go-wayland-only>
- `mint-x11`: <https://forums.linuxmint.com/viewtopic.php?t=468736>
- `mint-xda`: <https://www.xda-developers.com/linux-mint-ready-wayland-way-gnome-never-did/>
- `u2204-nv`: <https://www.phoronix.com/news/Ubuntu-22.04-NVIDIA-XOrg-Back>
- `kwin-8442`: <https://invent.kde.org/plasma/kwin/-/merge_requests/8442>
- `ostechnix-66`: <https://ostechnix.com/exclude-certain-windows-from-screen-recording-in-plasma-6-6/>
- `ewmh`: <https://specifications.freedesktop.org/wm-spec/latest/>
- `x-win`: <https://github.com/miniben-90/x-win>
- `window-calls`: <https://github.com/ickyicky/window-calls>
- `winreader`: <https://github.com/thpoll83/gnome-wayland-winreader>
- `wlr-ftl`: <https://wayland.app/protocols/wlr-foreign-toplevel-management-unstable-v1>
- `vicinae`: <https://github.com/vicinaehq/vicinae/issues/2300>
- `archwiki-a11y`: <https://wiki.archlinux.org/title/Accessibility>
- `xa11y`: <https://xa11y.dev/explanation/accessibility-quirks/>
- `ff-wmclass`: <https://bbs.archlinux.org/viewtopic.php?id=221549>
- `i3-faq`: <https://faq.i3wm.org/question/2867/how-do-i-make-firefox-open-a-private-browsing-window-on-another-workspace/>
- `logind`: <https://man7.org/linux/man-pages/man5/org.freedesktop.login1.5.html>
- `kpxc`: <https://github.com/keepassxreboot/keepassxc/issues/13745>
- `kpxc-unlock`: <https://github.com/sumwale/keepassxc-unlock>
- `archwiki-keyring`: <https://wiki.archlinux.org/title/GNOME/Keyring>
- `ss-spec`: <https://specifications.freedesktop.org/secret-service/latest-single/>
- `sd-creds`: <https://manpages.debian.org/testing/systemd/systemd-creds.1.en.html>
- `sd-35877`: <https://github.com/systemd/systemd/issues/35877>
- `tpm-udev`: <https://github.com/tpm2-software/tpm2-abrmd/issues/334>
- `wolftpm`: <https://github.com/wolfSSL/wolfTPM/blob/master/docs/system-interfaces.md>
- `prctl`: <https://man7.org/linux/man-pages/man2/prctl.2.html>
- `yama`: <https://www.kernel.org/doc/html/latest/admin-guide/LSM/Yama.html>
- `srelens`: <https://github.com/srelens/srelens/issues/951>
- `polkit-agent`: <https://github.com/singularityos-lab/singularity-polkit-agent>
- `fprintd`: <https://fprint.freedesktop.org/fprintd-dev/Device.html>
- `pidfd`: <https://www.corsix.org/content/what-is-a-pidfd>
- `ort-webgpu`: <https://onnxruntime.ai/docs/execution-providers/WebGPU-ExecutionProvider.html>
- `ort-33803`: <https://github.com/microsoft/onnxruntime/issues/33803>
- `ort-rocm`: <https://onnxruntime.ai/docs/execution-providers/ROCm-ExecutionProvider.html>
- `ov-npu`: <https://docs.openvino.ai/2025/openvino-workflow/running-inference/inference-devices-and-modes/npu-device.html>
- `npu-138`: <https://www.linuxcompatible.org/story/intel-npu-driver-1380-adds-ubuntu-2604-lts-support-and-major-kernel-70-upgrade/>
- `xdna-614`: <https://www.phoronix.com/news/Linux-6.14-DRM-Feature-Pull>
- `xdna-faq`: <https://github.com/Scottcjn/open-xdna/blob/main/FAQ.md>
- `xdna-dw`: <https://deepwiki.com/amd/xdna-driver>
- `pw-record`: <https://manpages.debian.org/testing/pipewire-bin/pw-record.1.en.html>
- `pw-recorder`: <https://github.com/jojowaldi/pipewire-recorder>
- `pw-harness`: <https://github.com/diononline-un/voice-harness/issues/3>
- `notif-spec`: <https://specifications.freedesktop.org/notification-spec/latest/>
- `sni-spec`: <https://www.freedesktop.org/wiki/Specifications/StatusNotifierItem/>
- `tray-aikido`: <https://help.aikido.dev/aikido-device-protection/deploying-aikido-endpoint/device-protection-mdm-guides/linux/install-device-protection-for-linux/tray-icon-support-on-linux>
- `tray-armbian`: <https://github.com/armbian/configng/pull/1116>
- `dnd-gnome`: <https://discourse.gnome.org/t/how-do-detect-do-not-disturb-via-dbus/17783>
- `dnd-portal`: <https://github.com/flatpak/xdg-desktop-portal/discussions/1321>
- `gs-portal`: <https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html>
- `autostart-spec`: <https://specifications.freedesktop.org/autostart-spec/latest/>
- `bg-portal`: <https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Background.html>
- `teams-2936`: <https://github.com/IsmaelMartinez/teams-for-linux/issues/2936>
- `gpui-linux`: <https://gpui.rs/docs/platforms/linux/>
- `zed-66824`: <https://github.com/zed-industries/zed/issues/66824>
- `ardia-7170`: <https://github.com/ardia-browser/ardia/issues/7170>
- `gpuice-27`: <https://github.com/Unity-Technologies/gpui-ce/pull/27>
- `gpuice-13`: <https://github.com/Unity-Technologies/gpui-ce/pull/13>
- `apt-signedby`: <https://safeguard.sh/resources/blog/signed-apt-repository-signed-by-instead-of-apt-key>
- `deb822`: <https://www.debian.club/en/administration/deb822>
- `tauri-aur`: <https://v2.tauri.app/distribute/aur/>
- `appimage-fuse`: <https://github.com/solardev-xyz/freedom-browser/issues/564>
- `flatpak-a11y`: <https://github.com/iFurySt/open-computer-use/issues/66>
- `flatpak-perms`: <https://github.com/flatpak/flatpak-docs/blob/master/docs/sandbox-permissions.rst>
- `flathub-review`: <https://itsfoss.com/getting-app-on-flathub/>
- `rustdesk-1537`: <https://github.com/rustdesk/rustdesk/discussions/1537>
- `userns-74`: <https://github.com/anthropic-experimental/sandbox-runtime/issues/74>
- `userns-himiko`: <https://himiko.cube.sg/wp/2024/07/ubuntu-24-04-lts-issues-with-apparmor-bwrap-and-an-intermediate-solution/>
- `seccomp`: <https://man7.org/linux/man-pages/man2/seccomp.2.html>
- `landlock`: <https://www.kernel.org/doc/html/v6.7/userspace-api/landlock.html>
- `landlock-news`: <https://landlock.io/news/4/>
- `glibc-map`: <https://gist.github.com/richardlau/6a01d7829cc33ddab35269dacc127680>
- `glibc-repology`: <https://repology.org/project/glibc/versions>

[portal-sc]: https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html
[portal-impl]: https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.impl.portal.ScreenCast.html
[portal-rel]: https://github.com/flatpak/xdg-desktop-portal/releases
[portal-1371]: https://github.com/flatpak/xdg-desktop-portal/issues/1371
[elem-207]: https://github.com/elementary/portals/issues/207
[xdph-wiki]: https://wiki.hypr.land/hypr-ecosystem/user/xdg-desktop-portal-hyprland/
[xdph-446]: https://github.com/hyprwm/xdg-desktop-portal-hyprland/issues/446
[cosmic-276]: https://github.com/pop-os/xdg-desktop-portal-cosmic/issues/276
[xdpw-src]: https://github.com/emersion/xdg-desktop-portal-wlr/blob/master/src/screencast/wlr_screencast.c
[xdpw-deepwiki]: https://deepwiki.com/emersion/xdg-desktop-portal-wlr/3.3-capture-backends
[xapp-31]: https://github.com/linuxmint/xdg-desktop-portal-xapp/pull/31
[archwiki-portal]: https://wiki.archlinux.org/title/XDG_Desktop_Portal
[mint27]: https://computingforgeeks.com/cinnamon-wayland-linux-mint/
[wlr-compat]: https://github.com/sjourdois/wlr-utils/blob/main/COMPATIBILITY.md
[wl-table]: https://absurdlysuspicious.github.io/wayland-protocols-table/
[wayfire-011]: https://wayfire.org/2026/07/24/Wayfire-0-11.html
[botmonster]: https://botmonster.com/self-hosting/wayland-screen-sharing-fix-video-calls-linux/
[pw-jammy]: https://www.ubuntuupdates.org/package/core/jammy/main/updates/pipewire
[pw-launchpad]: https://launchpad.net/ubuntu/+source/pipewire
[pw-deb12]: https://linuxgenie.net/install-pipewire-debian-12/
[portal-mirror]: https://plug-mirror.rcac.purdue.edu/ubuntu-ports/pool/main/x/xdg-desktop-portal
[wl-2026]: https://linuxmind.dev/2026/12/18/wayland-vs-x11-2026-when-to-switch/
[plasma68]: https://9to5linux.com/kde-plasma-6-8-desktop-environment-to-drop-the-x11-session-and-go-wayland-only
[mint-x11]: https://forums.linuxmint.com/viewtopic.php?t=468736
[mint-xda]: https://www.xda-developers.com/linux-mint-ready-wayland-way-gnome-never-did/
[u2204-nv]: https://www.phoronix.com/news/Ubuntu-22.04-NVIDIA-XOrg-Back
[kwin-8442]: https://invent.kde.org/plasma/kwin/-/merge_requests/8442
[ostechnix-66]: https://ostechnix.com/exclude-certain-windows-from-screen-recording-in-plasma-6-6/
[ewmh]: https://specifications.freedesktop.org/wm-spec/latest/
[x-win]: https://github.com/miniben-90/x-win
[window-calls]: https://github.com/ickyicky/window-calls
[winreader]: https://github.com/thpoll83/gnome-wayland-winreader
[wlr-ftl]: https://wayland.app/protocols/wlr-foreign-toplevel-management-unstable-v1
[vicinae]: https://github.com/vicinaehq/vicinae/issues/2300
[archwiki-a11y]: https://wiki.archlinux.org/title/Accessibility
[xa11y]: https://xa11y.dev/explanation/accessibility-quirks/
[ff-wmclass]: https://bbs.archlinux.org/viewtopic.php?id=221549
[i3-faq]: https://faq.i3wm.org/question/2867/how-do-i-make-firefox-open-a-private-browsing-window-on-another-workspace/
[logind]: https://man7.org/linux/man-pages/man5/org.freedesktop.login1.5.html
[kpxc]: https://github.com/keepassxreboot/keepassxc/issues/13745
[kpxc-unlock]: https://github.com/sumwale/keepassxc-unlock
[archwiki-keyring]: https://wiki.archlinux.org/title/GNOME/Keyring
[ss-spec]: https://specifications.freedesktop.org/secret-service/latest-single/
[sd-creds]: https://manpages.debian.org/testing/systemd/systemd-creds.1.en.html
[sd-35877]: https://github.com/systemd/systemd/issues/35877
[tpm-udev]: https://github.com/tpm2-software/tpm2-abrmd/issues/334
[wolftpm]: https://github.com/wolfSSL/wolfTPM/blob/master/docs/system-interfaces.md
[prctl]: https://man7.org/linux/man-pages/man2/prctl.2.html
[yama]: https://www.kernel.org/doc/html/latest/admin-guide/LSM/Yama.html
[srelens]: https://github.com/srelens/srelens/issues/951
[polkit-agent]: https://github.com/singularityos-lab/singularity-polkit-agent
[fprintd]: https://fprint.freedesktop.org/fprintd-dev/Device.html
[pidfd]: https://www.corsix.org/content/what-is-a-pidfd
[ort-webgpu]: https://onnxruntime.ai/docs/execution-providers/WebGPU-ExecutionProvider.html
[ort-33803]: https://github.com/microsoft/onnxruntime/issues/33803
[ort-rocm]: https://onnxruntime.ai/docs/execution-providers/ROCm-ExecutionProvider.html
[ov-npu]: https://docs.openvino.ai/2025/openvino-workflow/running-inference/inference-devices-and-modes/npu-device.html
[npu-138]: https://www.linuxcompatible.org/story/intel-npu-driver-1380-adds-ubuntu-2604-lts-support-and-major-kernel-70-upgrade/
[xdna-614]: https://www.phoronix.com/news/Linux-6.14-DRM-Feature-Pull
[xdna-faq]: https://github.com/Scottcjn/open-xdna/blob/main/FAQ.md
[xdna-dw]: https://deepwiki.com/amd/xdna-driver
[pw-record]: https://manpages.debian.org/testing/pipewire-bin/pw-record.1.en.html
[pw-recorder]: https://github.com/jojowaldi/pipewire-recorder
[pw-harness]: https://github.com/diononline-un/voice-harness/issues/3
[notif-spec]: https://specifications.freedesktop.org/notification-spec/latest/
[sni-spec]: https://www.freedesktop.org/wiki/Specifications/StatusNotifierItem/
[tray-aikido]: https://help.aikido.dev/aikido-device-protection/deploying-aikido-endpoint/device-protection-mdm-guides/linux/install-device-protection-for-linux/tray-icon-support-on-linux
[tray-armbian]: https://github.com/armbian/configng/pull/1116
[dnd-gnome]: https://discourse.gnome.org/t/how-do-detect-do-not-disturb-via-dbus/17783
[dnd-portal]: https://github.com/flatpak/xdg-desktop-portal/discussions/1321
[gs-portal]: https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html
[autostart-spec]: https://specifications.freedesktop.org/autostart-spec/latest/
[bg-portal]: https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Background.html
[teams-2936]: https://github.com/IsmaelMartinez/teams-for-linux/issues/2936
[gpui-linux]: https://gpui.rs/docs/platforms/linux/
[zed-66824]: https://github.com/zed-industries/zed/issues/66824
[ardia-7170]: https://github.com/ardia-browser/ardia/issues/7170
[gpuice-27]: https://github.com/Unity-Technologies/gpui-ce/pull/27
[gpuice-13]: https://github.com/Unity-Technologies/gpui-ce/pull/13
[apt-signedby]: https://safeguard.sh/resources/blog/signed-apt-repository-signed-by-instead-of-apt-key
[deb822]: https://www.debian.club/en/administration/deb822
[tauri-aur]: https://v2.tauri.app/distribute/aur/
[appimage-fuse]: https://github.com/solardev-xyz/freedom-browser/issues/564
[flatpak-a11y]: https://github.com/iFurySt/open-computer-use/issues/66
[flatpak-perms]: https://github.com/flatpak/flatpak-docs/blob/master/docs/sandbox-permissions.rst
[flathub-review]: https://itsfoss.com/getting-app-on-flathub/
[rustdesk-1537]: https://github.com/rustdesk/rustdesk/discussions/1537
[userns-74]: https://github.com/anthropic-experimental/sandbox-runtime/issues/74
[userns-himiko]: https://himiko.cube.sg/wp/2024/07/ubuntu-24-04-lts-issues-with-apparmor-bwrap-and-an-intermediate-solution/
[seccomp]: https://man7.org/linux/man-pages/man2/seccomp.2.html
[landlock]: https://www.kernel.org/doc/html/v6.7/userspace-api/landlock.html
[landlock-news]: https://landlock.io/news/4/
[glibc-map]: https://gist.github.com/richardlau/6a01d7829cc33ddab35269dacc127680
[glibc-repology]: https://repology.org/project/glibc/versions
