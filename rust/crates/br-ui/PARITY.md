# GPUI Port Parity Ledger (`br-ui` vs WinUI 3 `BetterRecall.UI`)

Complete 5-phase GPUI port of `src/BetterRecall.UI` (`rust/crates/br-ui`) in mock mode.

## Page-by-Page Parity Summary

| Page / State | Status | Remaining Deviation & Reason |
|---|---|---|
| **Main Window Shell** (`MainWindow`) | Matches (minor chrome note) | Caption buttons are drawn by GPUI (same 48×48 geometry/glyphs/colors, native Win32 `WindowControlArea` hit-testing) rather than WinAppSDK's `ReunionWindowingCaptionControls` HWND. |
| **Home** (`home`, `home_narrow`) | Matches | `UISettings.TextScaleFactor` is fixed at 1.0 (GPUI does not expose WinRT text-scale yet); exact match at default 100% scale. |
| **Search Window / Launcher** (`launcher`, `launcher_invoice`, `launcher_menu`) | Matches (minor popup/picker note) | Card `MenuFlyout` renders inside the launcher compositor root instead of a separate Win32 `PopupHost` HWND (GPUI has no popup child HWND API); `"Save as…"` writes directly to Downloads without WinRT `FileSavePicker`. Includes sweep fixes **S8-4**, **S8-5**, **S8-9**. |
| **Timeline** (`timeline`) | Matches (minor picker/tooltip note) | `CalendarDatePicker` flyout renders a single-month grid (no 3-level decade drill-down); slider scrubbing shows the hour in `MessageText` rather than a floating thumb tooltip. |
| **Replays** (`replays`) | Matches (minor picker note) | Export confirmation writes to a mock `Videos\BetterRecall-*.mp4` path without WinRT `FileSavePicker`. |
| **Replay Player** (`player`, in-app dialog) | Matches | Uses real MF+WASAPI decode/audio clock when an MP4 is supplied, or a real-time mock preview over demo screenshots when mock clips have no file on disk. |
| **Ask** (`chat` + Launcher Ask view) | Matches | Shared `ChatView` ported verbatim (sidebar, bubbles, source chips opening `DetailPane`, off state, usage line, rename/delete dialogs). Mock replies are synchronous rather than chunk-streamed over a named pipe. |
| **Benchmark** (`bench`) | Matches | Collapsed stack width uses measured `833px` (`1100px` when Raw results expanded) to match WinUI's content-sized `PageStackStyle`. |
| **Danger zone** (`danger`) | Matches + **S8-6** | Export uses a mock `.zip` path without WinRT `FileSavePicker`; date/time pickers use direct click step controls rather than WinUI looping wheel popups. Fixes **S8-6**: Purge All prompts for the unlock password whenever Hello is unavailable and a password is set (`--mock-password` reproduces Hello missing). |
| **Audit log** (`audit`) | Matches | — |
| **Consent / First-run** (`consent`, `firstrun`) | Matches | `--mock-firstrun` opens `ConsentPage` (`"Before BetterRecall starts"`), hiding NavView and StatusBar; post-consent benchmark offer routes to `Bench` (`run`) or `Home`. |
| **Locked / Password / UnlockPanel** (`locked`, `password`, Launcher locked) | Matches + **S8-9** | Shared `UnlockPanelView` covers data pages and Launcher body (keeping Launcher's top-right Close button uncovered and first in Tab order, **S8-9**); Home remains visible with `"Unlock"` button matching WinUI. |
| **Storage warning** (`storage`) | Matches | Top `StorageBar` warning `InfoBar` with `"Storage settings"` action button and dismiss button. |
| **Settings (0.4.6: Windows 11 Settings frame)** (`settings_*`, `settings_narrow`) | Deviates on purpose (user decision 2026-12-08) | The Settings frame, left category nav, breadcrumb header, category pages with sub-category cards and "Find a setting" follow the Windows 11 Settings app, not WinUI `SettingsPage`. The pages inside Settings (Models, Benchmark, About, ...) keep their WinUI look. Five categories (Y-Q1); metrics to confirm against Windows 11 Settings screenshots at 100 % scale. `Path` `Browse` fills a mock path (no WinRT `FolderPicker`). |
| **Settings — Models** (`settings_models`) | Matches (enhanced mock) | WinUI's `MockAgent.cs` lacked `models` verbs (showing `"Unknown command"`); GPUI's `MockAgent` implements them so the real `ModelsPage.xaml` cards and download dialogs render cleanly. |
| **Settings — Update** (`settings_update`) | Matches (enhanced mock) | WinUI's `MockAgent.cs` lacked `update` verbs; GPUI's `MockAgent` implements `update_status`/`update_check` so the real `UpdatePage.xaml` cards render cleanly. |
| **Shortcuts** (`shortcuts`) | Matches | Shortcut recorder validates modifiers and clashes locally without registering system-wide Win32 hotkeys in mock mode. |
| **Extra GPUI views** (`mcp`, `about`, `help`, Help intro) | Matches Fluent kit | Restyled to `FluentTheme`, `fluent_card`, `FluentButton`, `FluentInfoBar`, `FluentToggleSwitch`, and WinUI typography ramp (`settings_demo.rs` deleted; `#![allow(dead_code)]` removed). |

---

## Global Kit & Platform Notes

### Fluent Foundation (`src/fluent/`)
- **Theme tokens (`tokens.rs`)**: Exact ARGB values from Windows App SDK 2.6.5 `generic.xaml` for Dark (`Default`) and High Contrast (`GetSysColor`), plus live Windows `AccentPalette` registry lookup (`Light3..Dark3`). **Light deviates on purpose** (0.7.0 hand test round 1: too bright, sections did not stand out): `window_tint` darkens the Mica window by 7 %, the content layer is 30 % white instead of 50 %, solid backgrounds are darker (base `#EAEAEA`, secondary `#D9D9D9`), card, divider and hover fills are stronger, and the status text colours are darker to keep 4.5:1. Catppuccin Latte cards use 70 % crust instead of 35 %, and its accent and error text mixes in 15 % text colour. Text boxes take the WinUI pointer-over fill.
- **Typography (`typography.rs`)**: Exact WinUI 3 sizes, line heights, weights, and optical font families (`Segoe UI Variable Text` / `Segoe UI Variable Display`) so stacked Vietnamese diacritics (`"Tiếng Việt đây"`, `"Ổ"`), Japanese, and emoji never clip.
- **Controls (`controls.rs`)**: `FluentButton`, `FluentHyperlinkButton`, `FluentToggleButton`, `FluentToggleSwitch`, `FluentCheckBox`, `FluentDropdownButton`, `FluentCalendarDatePicker`, `FluentSlider`, `FluentInfoBar` (with wrapping message layout), `FluentProgressRing`, `FluentProgressBar`, `render_fluent_text_box`, `render_fluent_number_box`, `fluent_card`, `fluent_keycap`, `render_dropdown_popup`, `render_menu_flyout`, `render_content_dialog`.
- **Shared GPUI kit deviations**:
  - **Elevation border gradients**: GPUI `div()` supports solid per-side border colors rather than 2-stop vertical `LinearGradientBrush` strokes; uses the dominant WinUI stroke stop per state.
  - **In-app acrylic on popups**: GPUI-CE lacks in-app acrylic blur on popovers; popups use opaque `SolidBackgroundFillColorTertiary` (`#282828` dark / `#F6F6F6` light) with `SurfaceStrokeColorFlyout`, matching WinUI's acrylic fallback.
  - **ToggleSwitch pressed knob stretch**: Rest (12×12), hover (14×14), and 150ms cubic-out slide match WinUI 3; pointer-press horizontal pill stretch (17×14) is omitted.
  - **Mock data & thumbnails (`mock/agent.rs`, `args.rs`)**: Exact port of .NET `System.Random(42)` (`Net5CompatSeedImpl` Knuth subtractive generator), FIPS 180-4 SHA-256 audit hashes, `MockAgent.cs: RenderFallback` pixel formula (truncating `/` and `%`), and real system time by default (`Utc::now()`, matching WinUI's `TimeProvider.System`), plus `--mock-now <ISO 8601>` for deterministic test pinning. Demo PNGs are only loaded when `--assets <dir>` is passed explicitly (matching WinUI's default fallback renders).

---

## Confirmed Sweep Fixes Implemented in GPUI
1. **S8-4 (Detail pane)**: Title row keeps the capture title clamped to 2 lines (`max_h=38px`); long on-screen OCR text renders in a dedicated `"Text on screen"` section below metadata and Replay/Describe buttons so action buttons are never pushed out of view.
2. **S8-5 (Search window Ask view)**: `MainShell` notifies `LauncherView::on_settings_changed` on every Settings save / Home toggle even while the launcher window is hidden; Ask view reflects `ai.enabled` live and shows `"Cloud chat is off"` + `"Open AI settings"` when off.
3. **S8-6 (Danger zone Purge All without Windows Hello)**: `effective_unlock_mode` resolves `Password` mode whenever Windows Hello is unavailable and a password is set (even if `security.unlockMethod` is `"hello"`). Purge All prompts for and verifies the unlock password instead of falling back to a Hello prompt that cannot succeed. `--mock-password` sets `hello_available = false` in `MockAgent` to reproduce this state directly.
4. **S8-9 (Search window locked state)**: `UnlockPanelView` sits below the search/close header row so the top-right Close button stays uncovered, clickable, and first in Tab order above Unlock.
5. **Timeline polish**: `NextDay` stays enabled on today's date (safe no-op click matching WinUI) and the `20×20` `Busy` `ProgressRing` slot stays reserved so `MessageText` aligns to WinUI's horizontal offset.

---

## Settings Group Width Note (stale since 0.4.6: `fluent/page.rs` replaced fixed widths; Settings follows Windows 11 Settings)
In WinUI 3, `SettingsPage.xaml`'s `PageStackStyle` sets `HorizontalAlignment="Left"` and `MaxWidth="1000"` (`Padding="24,20,24,32"`), causing each group's stack to shrink-wrap to its widest row. In GPUI (`src/views/settings.rs`), each group uses a **fixed per-group `max_w` measured from the WinUI reference captures** (`appearance: 689`, `capture: 954`, `keyframes: 856`, `replay: 965`, `audio: 558`, `privacy: 982`, `ocr: 990`, `index: 986`, `inference: 998`, `governance: 530`, `security: 987`, `ipc: 960`, `storage: 944`, `retention: 972`, `log: 314`, `ai: 985`) with `.w_full().max_w(...)` so narrow viewports still shrink smoothly. Because these widths are fixed per group rather than dynamically sized to text width, they will drift if localized strings or labels change.

## Motion (0.4.3)
Timings follow WinUI 3: hover and press colours 83 ms (`BrushTransition`), flyouts, menus, banners and dialog smoke 167 ms, dialogs and page changes 250 ms, all on the 0,0,0,1 decelerate curve (`src/motion.rs`). Window show and hide use Windows' own DWM transitions, turned off with `DWMWA_TRANSITIONS_FORCEDISABLED` under reduced motion. GPUI draws on the compositor clock (`DwmFlush`), so animations run at the monitor's refresh rate. Reduced motion (`--motion limited`, or Windows Animation effects off) renders every end state at once. **Deviation:** GPUI has no scale transform, so `ContentDialog` fades in and rises 16 px instead of scaling from 1.05.
