# GPUI Port Parity Ledger (`br-ui` vs WinUI 3 `BetterRecall.UI`)

Phase 1 of 5: Fluent foundation, MainWindow shell, Home page, MockAgent data layer, and CLI args.

## Fluent Foundation (`src/fluent/`)

### Matches
- **Theme tokens (`tokens.rs`)**: Exact ARGB values from Windows App SDK 2.6.5 `generic.xaml` for Dark (`Default`) and Light (`Light`), including text fills, control fills, control strong/alt fills, subtle fills, card/layer/solid backgrounds, stroke colors, focus outer/inner strokes, and semantic system fills (`Success`, `Caution`, `Critical`, `Neutral`, `Attention` + `*Background`).
- **System accent ramp**: Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Accent\AccentPalette` (`Light3..Dark3`) directly from Windows and maps `SystemAccentColorLight2`/`Light3` (Dark) and `SystemAccentColorDark1`/`Dark2`/`Dark3` (Light) identically to WinUI 3.
- **High Contrast**: Reads Windows `GetSysColor` (`COLOR_WINDOW`, `COLOR_WINDOWTEXT`, `COLOR_BTNFACE`, `COLOR_BTNTEXT`, `COLOR_GRAYTEXT`, `COLOR_HIGHLIGHT`, `COLOR_HIGHLIGHTTEXT`, `COLOR_HOTLIGHT`) and restores visible borders on `SubtleButton` as in `App.xaml`.
- **Typography ramp (`typography.rs`)**: Exact WinUI 3 sizes, line heights, weights, and optical font families (`Segoe UI Variable Text` for Caption 12/16, Body 14/20, BodyStrong 14/20, BodyLarge 18/24, Subtitle 20/28; `Segoe UI Variable Display` for Title 28/36, TitleLarge 40/52, Display 68/92).
- **Icons (`icons.rs`)**: Uses `Segoe Fluent Icons` with the exact glyph codepoints from `MainWindow.xaml` and `HomePage.xaml(.cs)`.
- **Controls (`controls.rs`)**:
  - `FluentButton` (`Standard`, `Accent`, `Subtle`, `Danger`): `ButtonPadding` 11/5/11/6, `MinHeight` 32, `CornerRadius` 4, rest/hover/pressed/disabled/focus states, Enter/Space activation.
  - `FluentHyperlinkButton`: subtle hover/pressed fills, accent text ramp, focus visual.
  - `FluentToggleSwitch`: 40×20 track (`CornerRadius` 10), 12×12 rest / 14×14 hover knob, animated 150ms cubic-out slide honoring Limited Motion, 52×40 hit container when labels are empty.
  - `FluentTextBox` / `FluentPasswordBox`: 32px height, 14/20 line box (`py=4`, `pl=10`, `pr=6`), preventing vertical clipping of stacked Vietnamese diacritics ("Tiếng Việt đây", "Ổ"), Japanese, and emoji.
  - `FluentComboBox`: 32px height, `CornerRadius` 4, 14/20 line box.
  - `FluentCard`: `CardBackgroundFillColorDefault`, 1px `CardStrokeColorDefault`, `CornerRadius` 8, default padding 16.
  - `FluentInfoBar`: `MinHeight` 48, `CornerRadius` 4, 16×16 circular severity icon badge, title + message + optional action button + 38×38 close button.
  - `FluentKeycap`: `ControlFillColorDefault`, `ControlStrokeColorDefault`, border 1/1/1/2, `CornerRadius` 4, padding 8/2/8/3, Caption 12/16.
  - `FluentProgressRing`: 32×32, 3px arc in `AccentFillColorDefault`, animated rotation honoring Limited Motion.
  - Two-ring keyboard focus visual (`FocusStrokeColorOuter` 2px + `FocusStrokeColorInner` 1px) via GPUI crisp box shadows.

### Deviations
- **Elevation border gradients (`ControlElevationBorderBrush`, `AccentControlElevationBorderBrush`, `TextControlElevationBorderBrush`)**:
  - *What*: WinUI 3 uses a 2-stop vertical `LinearGradientBrush` on the 1px button/input border stroke (subtle light-from-above bezel). GPUI `div()` supports uniform solid border colors per side rather than a gradient border brush.
  - *Why*: GPUI's `Style` border paint only accepts `Hsla` solid colors.
  - *How close*: Uses the dominant WinUI stroke stop per state (`control_elevation_bottom` at rest, `control_elevation_top` on hover, `control_stroke_default` pressed/disabled), visually matching within 1–2 alpha steps.
- **ComboBox dropdown acrylic**:
  - *What*: WinUI 3 `ComboBox` dropdown uses `AcrylicInAppFillColorDefaultBrush`.
  - *Why*: GPUI-CE does not have in-app acrylic backdrop blur on popovers.
  - *How close*: Uses opaque `SolidBackgroundFillColorTertiary` (`#282828` dark / `#F9F9F9` light) with `SurfaceStrokeColorFlyout` border, matching WinUI's acrylic fallback brush.
- **ToggleSwitch pressed knob stretch**:
  - *What*: WinUI 3 widens the circular knob from 14×14 to a 17×14 pill during pointer press.
  - *Why*: GPUI `RenderOnce` `.active()` style applies to the parent container rather than morphing a child element's width independently without per-frame pointer tracking.
  - *How close*: Rest (12×12), hover (14×14), animated slide (150ms cubic-out), and track active fill all match WinUI 3.

## Main Window Shell (`src/views/shell.rs`, `src/fluent/title_bar.rs`, `src/fluent/nav_view.rs`)

### Matches
- **Window metrics**: Default `1200×800` DIPs, min `640×480` DIPs (`MainWindow.xaml.cs`), `WindowsWindowBackground::MicaBackdrop`, created hidden and shown with `platform::show_hwnd` after `apply_display_affinity`.
- **Title bar (`FluentTitleBar`)**: 48px tall (`TitleBarHeightOption.Tall`), transparent over Mica, 16px left padding, 16px `\uE81C` app icon, 10px gap, `"BetterRecall"` in Caption 12/16, native Win32 hit-tested `WindowControlArea::Drag` and 48×48 Minimize/Maximize/Restore/Close caption buttons with exact `WindowHelpers.ApplyTheme` active/inactive/hover/pressed colors.
- **NavigationView**: Exact 8 menu items (`Home`, `Timeline`, `Ask`, `Replays`, `Benchmark`, `Danger zone`, `Audit log`, `Shortcuts`) with exact icons and order, `Settings` pinned in the footer, `OpenPaneLength = 260`, `CompactPaneLength = 48`, `IsBackButtonVisible="Collapsed"`, `PaneDisplayMode="Auto"` breakpoints (`< 641` Minimal with 28px content indent, `641..1008` Compact, `>= 1008` Expanded), `40×36` toggle button at `(4, 6)`, 36px item height with 4px spacing, animated `3×16` selection indicator pill, Settings collapses pane to compact icons, `ContentGrid` `LayerFillColorDefault` fill + 1px top/left border + 8px top-left corner radius.
- **Banners & StatusBar**: `StorageBar` (`--mock-storage`) and `ActionBar` stacked above page content with `24,8,24,0` margins; 41px bottom `StatusBar` hidden on `Home` and `Consent`, visible on other pages with `StateLine`, responsive `StatusLine` (`<1000`/`<800`/`<700` breakpoints), and `Pause`/`Lock`/`Search` buttons.
- **Placeholder & legacy views**: Unported WinUI pages (`Timeline`, `Ask`, `Replays`, `Benchmark`, `Danger zone`, `Audit log`, `Shortcuts`, `Consent`, `Settings`) show their WinUI `Title` heading; existing `Player`, `MCP`, `About`, `Help`, and `FirstRunView` remain reachable via `--page` / `--mock-firstrun`; `SettingsDemoView` removed from navigation.

### Deviations
- **Caption button native animations / Snap Layout flyout visuals**:
  - *What*: Caption buttons are drawn by GPUI using Segoe Fluent Icons glyphs (`E921`/`E922`/`E923`/`E8BB`) and exposed to Win32 via `WindowControlArea::{Min,Max,Close}`.
  - *Why*: GPUI-CE draws its own client title bar rather than hosting WinAppSDK's `ReunionWindowingCaptionControls` HWND.
  - *How close*: Same 48×48 geometry, same 10px glyphs, same colors (`WindowHelpers.ApplyTheme`), and Win32 `HTMINBUTTON`/`HTMAXBUTTON`/`HTCLOSE` hit-testing still triggers Windows Snap Layouts on maximize hover.
- **Mica composition behind `Root`**:
  - *What*: `Theme::colors.background` is set transparent in Dark/Light so `gpui_component::Root` does not paint an opaque fill over DWM Mica; opaque windows (`LauncherView`) paint `solid_bg_base` explicitly.
  - *Why*: `gpui_component::Root` paints `theme.tokens.background` across the entire surface.
  - *How close*: Real Windows 11 Mica renders behind the title bar and navigation pane, and `LayerFillColorDefault` alpha-composites over it in the content grid exactly as in WinUI 3.

## Home Page (`src/views/home.rs`)

### Matches
- **Layout & spacing**: Scrollable `24,8,24,24` page padding, 16px row/column spacing, `"Home"` Title (`mb=12`), Status card (`Padding="20,16"`), two equal columns at `content_width >= 820px` and single stacked column below `820px` (`home_narrow` 800×700).
- **Status card**: 52×52 `CornerRadius=10` accent tile with 26px `\uE81C`, `"BetterRecall"` Subtitle, 10×10 status dot (`Success` green / `Caution` yellow / `Neutral`), status text (`Capturing  ·  Unlocked until h:mm AM/PM  ·  No-network guarantee off: cloud describe is on.`), `Pause`/`Resume` AccentButton (`MinWidth=96`) and `Lock`/`Unlock` Button (`MinWidth=96`), and wrapping 150×48 stat cells (6 when unlocked, 2 when locked).
- **Quick access card**: `Padding="16,12,16,16"`, `"Quick access"` BodyStrong, 7 subtle tiles (`116×84` inside `124×92` cells) with 24px accent icons and 14px labels; Search opens Launcher, others navigate.
- **Shortcuts card**: `Padding="16,12,16,16"`, `"Shortcuts"` BodyStrong + `"Change"` HyperlinkButton (`Padding="8,2"`), 36px rows with WinUI `KeyChipStyle` keycaps.
- **Features card**: `Padding="16,12,8,12"`, `"Features"` BodyStrong, 8 rows (`MinHeight=44`, 12px column spacing) with 16px icons, labels, `FluentToggleSwitch`, and `34×30` subtle chevron buttons navigating to `settings:<group>`.
- **Variants**: Supports unlocked, `--mock-locked`, `--mock-password`, and `--mock-storage` states identically to WinUI.

### Deviations
- **Unlock button click on Home / StatusBar (Phase 1)**:
  - *What*: Clicking `Unlock` unlocks the mock agent directly instead of opening the `UnlockPanel` overlay.
  - *Why*: `UnlockPanel` is scheduled for a later phase.
  - *How close*: Locking hides the 4 capture/storage stats and flips `Lock` to `Unlock`; clicking `Unlock` restores unlocked state immediately.
- **Windows `UISettings.TextScaleFactor`**:
  - *What*: Stat (`150×48`) and tile (`124×92`) wrap grid cell dimensions use 1.0 text scale factor.
  - *Why*: GPUI does not expose WinRT `UISettings.TextScaleFactor` automatically yet.
  - *How close*: Exact match at default 100% text scale (96 DPI reference screenshots).

## Mock Data Layer (`src/mock/`) & CLI (`src/args.rs`)

### Matches
- `AgentApi` trait separates UI from transport so a real named-pipe client can drop in later.
- `MockAgent` ports `MockAgent.cs` + `MockBench.cs` data, defaults (`ai.enabled = true`, `retention.days = 30`, `pending = 3`, `device = "NPU"`, `unlocked_until = now + 15m`, 3-day seeded capture stream, 4 replays + replay frames, 25 audit entries, 4 history items, sample chat, full hardware/inference/encoder benchmark report, models list, update status), and all commands (`pause`, `resume`, `lock`, `unlock`, `set_*_setting`, `search`, `timeline`, `replays`, `history` add/delete/clear, `purge` preview/confirm, `describe` preview/send, etc.).
- `LaunchArgs` supports all WinUI `AppArgs.cs` flags (`--mock`, `--mock-capturable`, `--mock-locked`, `--mock-password`, `--mock-passphrase`, `--mock-firstrun`, `--mock-storage`, `--mock-query`, `--mock-menu`, `--hidden`, `--page <...|settings[:group]>`, `--replays`, `--settings`) plus all existing `br-ui` extra flags and page names (`player`, `mcp`, `about`, `help`).

### Deviations
- **Capture count PRNG**:
  - *What*: Rust `MockAgent` uses SplitMix64 seeded with `42` rather than .NET `System.Random(42)` (Knuth subtractive generator).
  - *Why*: .NET's `System.Random` implementation is runtime-specific; the capture count already varies slightly (~820–823) by time-of-day even in WinUI.
  - *How close*: Produces the same ~820 captures (~32 MB, oldest 3 days ago) with identical app/title/transcript distributions.

## Search Window / Launcher & Detail Pane (`src/views/launcher.rs`, `src/views/detail_pane.rs`, `src/views/templates.rs`)

Phase 2 of 5: `LauncherWindow.xaml(.cs)`, `DetailPane.xaml(.cs)`, `Templates.xaml`, and launcher `ViewModels.cs` / `ViewHelpers.cs`.

### Matches
- **Window chrome & lifecycle**: Client `1204×732` DIPs (matching WinUI `1220×740` outer / `1204×732` client, min `720×480`), borderless client chrome with Windows 11 rounded corners (`DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND`), `WindowsWindowBackground::MicaBackdrop`, hidden from taskbar & Alt-Tab (`WS_EX_TOOLWINDOW`), `HWND_TOPMOST` honoring `ui.searchAlwaysOnTop`, positioned on the cursor monitor horizontally centered and 1/3 down (`CenterOnCursorMonitor`), `WDA_EXCLUDEFROMCAPTURE` before first show via `platform::show_hwnd`, hides and drops decrypted data on deactivation (except while dropdown/menu/dialog/lock is open), Escape, Close button, and Alt+F4.
- **Search bar row (`Padding="16,16,16,8"`, `ColumnSpacing=8`)**: `45px`-tall `SearchBox` (`Segoe UI Variable Text 20/26`, focused `ControlFillColorInputActive` + 2px `AccentFillColorDefault` bottom border, clear `×` button when non-empty, `Busy` ProgressRing, full GPUI IME composition & caret candidate window, `BR_UI_TRACE_INPUT` UTF-16 stderr trace, `SelectAll` on show), `44×45` `AskToggle` (`\uE8BD`), `44×45` `CloseButton` (`\uE711`).
- **Filter row (`Padding="16,0,16,8"`, `ColumnSpacing=8`)**: Four WinUI `ComboBox` dropdowns (`Any time`, `Screen and audio`, `All apps`, `All websites` with facet counts, min/max widths `150/130/150..240/150..240`, `32px` height, `\uE70D` chevron, popup with `3×16` accent selection indicator) and wrapping `"N results in M ms"` summary text.
- **Grouped results & cards**: Sections in display order (`Text matches`, `Visual matches`, `Audio matches`, `Replay matches`) with `48px` header (`16px SemiBold`, count pill, `"Show all (N)"` HyperlinkButton expanding beyond 3), `264×178` `CornerRadius=8` cards with `4px` grid gap, `2px` accent selection outline, `"Found <q>  ·  <age>"` + `"..."` button, `142px` media box with demo PNGs from `assets\demo` (or WinUI-matching `RenderFallback` generator), audio microphone + transcript snippet, `"Weak match"` caution badge, and bottom-left source chip pill (`20×20` accent circle initial + domain/app).
- **Empty & recent searches state (`--mock-query " "`)**: `HistoryPanel` (`420px` list, `"Recent searches"` + `"Clear history"`, `40px` rows with `\uE81C` icon and `32×28` remove button) and centered `EmptyHint` (`\uE721` 32px + prompt text) when history is empty.
- **Card context menu (`--mock-menu`, `"..."`, right-click, `Shift+F10`)**: `MenuFlyoutPresenter` look (`CornerRadius=8`, `SolidBackgroundFillColorTertiary`, `SurfaceStrokeColorFlyout`, `29px` rows, `16px` icons, `"Copy image"`/`"Copy text"` + `Ctrl+C`, `"Save as…"` `\uE792`, separator, `"Delete"` + `Del`, `"Delete all from <app>"` `\uE74D`, `"Delete all from <site>"` `\uE774`, keyboard navigation & focus ring).
- **Keyboard & clipboard**: `Ctrl+F`/`F3` focuses + selects search, `Down` moves into results/history, arrow keys navigate across sections (`Up` on top row returns to search), `Enter` commits history, `Del` opens Delete confirmation dialog, `Ctrl+C` copies PNG/text with clipboard history & cloud sync exclusion (`platform::clipboard`).
- **Detail pane (`380px` wide / `280px` below `900px`)**: `LayerFillColorDefault` + 1px left border, `16px` padding, empty state (`"Select a result to see it here."`), 16:9 keyframe preview (or `40px` audio icon), multi-line OCR text (`BodyStrong`), `app  ·  site`, timestamp/duration, `"Open replay at m:ss"` and `"Describe"` buttons, Describe preview `ContentDialog` + result `InfoBar`, audio `Transcript` section.
- **Footer bar (`45px`, `LayerFillColorDefault`, 1px top border)**: Full status line (`Capturing  ·  Unlocked until …  ·  Device: NPU  ·  3 waiting  ·  N captures, M MB`) and `Timeline` / `Replays` / `Settings` HyperlinkButtons activating MainWindow.

### Deviations
- **Card context menu (`MenuFlyout`) windowing**:
  - *What*: WinUI 3 hosts `MenuFlyout` in a separate Win32 `PopupHost` HWND that can extend outside the launcher window bounds.
  - *Why*: GPUI renders overlays inside the window's compositor root rather than spawning separate borderless popup HWNDs per menu.
  - *How close*: Identical `MenuFlyoutPresenter` dimensions, colors, icons, accelerators, separator, focus visual, and shadow; positioned at the same anchor and clamped inside the launcher window so it never clips or deactivates the launcher.
- **Save as… file picker**:
  - *What*: WinUI 3 opens a WinRT `FileSavePicker` dialog.
  - *Why*: `br-ui` builds without WinRT / `Win32_UI_Shell_Common` dialog dependencies in mock mode.
  - *How close*: Writes the exact same `"BetterRecall yyyy-MM-dd HHmmss.{png|txt}"` decrypted file to the user's Downloads folder and displays the exact `"Saved <name>. The file is not encrypted."` message.
- **Inline Ask chat (`AskToggle`) & Lock overlay (`UnlockPanel`)**:
  - *What*: Toggling Ask on shows a basic prompt/reply view and locked state shows a simple Unlock button; full `ChatView` and `UnlockPanel` are scheduled for later phases.
  - *Why*: Those controls are ported in Phases 3–4.
  - *How close*: Toggling Ask hides filters/results and sends the search text on Enter; unlocking restores search and side data immediately.

## Timeline Page (`src/views/timeline.rs`)

Phase 3 of 5: `TimelinePage.xaml(.cs)` and `TimelineViewModel` (`ViewModels.cs`).

### Matches
- **Layout & spacing**: `24,8,0,0` outer padding, `8px` row spacing, `"Timeline"` `PageTitleStyle` (`Title 28/36 SemiBold`, `mb=12`), responsive right `DetailPane` column (`380px` at `content_width >= 900`, `280px` at `720..900`, overlay over tiles with top-right `CloseDetail` `\uE711` button below `720px`).
- **Day toolbar**: `PrevDay` (`38×27`, `\uE76B`), `DayPicker` (`FluentCalendarDatePicker` `111×32` `M/d/yyyy` + `\uE787` opening a WinUI `CalendarView` month-grid flyout with future dates disabled), `NextDay` (`38×27`, `\uE76C`, disabled on today), `"Today"` button (`61×32`), and `MessageText` (`N captures`, `N captures (the first 5,000 of the day)`, empty / pending indexing count).
- **24-hour activity scrubber**: `56px`-tall 24-bar histogram (`2px` column spacing, `2px` empty baseline in `ControlStrongFillColorDisabled`, `6 + 46 * count / max` accent bars, `0.45` dimming for non-selected hours) above `"Whole day"` `FluentToggleButton` (accent when checked) + `24`-step `FluentSlider` (`TickPlacement=BottomRight` 24 vertical ticks, `4px` rounded track, `20px` thumb with `12/14/10px` inner accent dot).
- **Capture grid & detail pane**: Scrollable wrapping grid of `232×180` `CaptureTileTemplate` tiles (`4px` gap, 3 columns at 1400×843), empty initial detail prompt (`"Select a result to see it here."`), `DetailPane` with preview, OCR lines, Describe dialog/banner, and `"Open replay at m:ss"` navigation to Replays.
- **Keyboard, context menu & locked state**: Arrow keys navigate across grid columns, `Escape` closes dialogs/menus/overlay detail, `Ctrl+C` copies capture with clipboard history exclusion, `Ctrl+S` saves copy, `Delete` opens Delete `ContentDialog`, `Shift+F10` / right-click opens `MenuFlyout` (Copy, Save as…, Delete, Delete all from app/site), locked state prompts Unlock.

### Deviations
- **CalendarDatePicker flyout animations & decade zoom**:
  - *What*: `render_calendar_popup` renders a single-month day grid with Prev/Next month buttons rather than WinUI's 3-level month/year/decade drill-down animation.
  - *Why*: GPUI has no built-in `CalendarView`; a clean month-grid flyout covers all day navigation while keeping the exact trigger geometry and WinUI surface styling.
  - *How close*: Exact `111×32` trigger, `M/d/yyyy` formatting, today accent circle, selected outline, and future-date disabling.
- **Slider tooltip while scrubbing**:
  - *What*: WinUI `Slider` shows a floating thumb tooltip (`8:00 AM`) above the thumb while dragging; GPUI shows the selected hour in `MessageText` (`"N captures · 8:00 AM"`) and highlights the corresponding histogram bar.
  - *Why*: Keeps `FluentSlider` lightweight and avoids floating-tooltip clipping across overlay boundaries.
  - *How close*: Immediate visual feedback on both the 24-bar histogram and toolbar summary while scrubbing.

## Replays Page & Replay Player (`src/views/replays.rs`, `src/views/player.rs`, `src/platform/audio.rs`, `src/platform/video.rs`)

Phase 3 of 5: `ReplaysPage.xaml(.cs)` and WinUI `MediaPlayerElement` / `MediaTransportControls` layout.

### Matches
- **Page header & toolbar**: `24,8,24,24` padding, `12px` row spacing, `"Instant replays"` `PageTitleStyle` (`mb=12`), Accent `"Save replay now"` button, Standard `"Refresh"` button, and `20×20` `FluentProgressRing`.
- **InfoBars**: Permanent Warning `FluentInfoBar` (`"Exported copies are not encrypted"` stacked vertically over the body message with badge aligned to the title row, matching `replays.png`), plus closable `ResultBar` for Save/Export/Error and replay-match deep links (`replays:<id>@<ms>` -> `"Replay match"` + `"Play from m:ss"`).
- **Replay list**: `57px`-tall rows (`16px` horizontal padding, `22px` `\uE714` icon, full en-US `"f"` date/time in `BodyStrong`, `"{m:ss} · {size} · encrypted|not encrypted"` in `Caption`, Standard `"Play"` and `"Delete"` buttons), right-click `MenuFlyout`, empty state (`"No saved replays. Press the replay hotkey or Save replay now."`), and locked state.
- **Dialogs & in-app player**: Export warning `ContentDialog` (`"Export an unencrypted copy?"`), Delete Danger `ContentDialog` (`"Delete replay?"`), and WinUI in-app player `ContentDialog` (`"Replay of {when} from {m:ss}"`, `"Open in default player"`, `"Close"`).
- **WinUI `MediaTransportControls` player (`PlayerView`)**: Black `ObjectFit::Contain` viewport, Fluent bottom transport bar with elapsed/duration labels + `FluentSlider` seek bar, Skip back (`-10s`), Play/Pause (`\uE768`/`\uE769`), Skip forward (`+30s`), Mute/Volume (`\uE767`/`\uE74F`) + `FluentSlider` volume control wired to WASAPI PCM gain (`apply_pcm_gain`), Full-window toggle (`\uE740`/`\uE73F`) hiding shell chrome/dialog chrome, and keyboard shortcuts (`Space`, `Left`/`Right`, `M`, `F`, `F2`, `Escape`). Preserves the MF+WASAPI decode thread, `AudioClockTracker` seek generations, `request_animation_frame()` vsync pull, `on_enter`/`on_leave`, and `--video`/`--offset-ms`/`--stats` CLI behavior.

### Deviations
- **Export FileSavePicker & mock video file**:
  - *What*: Confirming `"Choose where to save"` calls `agent.replay_export` directly using a default `Videos\BetterRecall-*.mp4` path instead of a WinRT `FileSavePicker`, and when no real MP4 exists on disk in mock mode, the in-app player runs a real-time mock playback preview over a demo screenshot (or plays `--video <path>` if supplied).
  - *Why*: Mock replays do not write real MP4 streams on disk and `br-ui` builds without WinRT picker dependencies.
  - *How close*: Exercises the exact export warning dialog, result banner, in-app player layout, seek/play/pause/volume/full-window controls, and uses the real MF+WASAPI engine whenever a real MP4 file is present.

## Settings, Models, Update & Shortcuts (`src/views/settings_schema.rs`, `src/views/settings.rs`, `src/views/models_page.rs`, `src/views/update_page.rs`, `src/views/shortcuts.rs`)

Phase 4 of 5: `SettingsShellPage`, `SettingsPage`, `EditorControls`, `SecretCards`, `ModelsPage`, `UpdatePage`, `ShortcutsPage`, plus sweep fixes S8-4, S8-5, S8-9, and Timeline toolbar polish.

### Matches
- **Settings shell (`SettingsShellPage.xaml(.cs)`)**: Inner NavigationView with `"Settings"` `Subtitle` header and all 18 groups in exact WinUI order (`Appearance`, `Capture`, `Keyframes`, `Instant replay`, `Audio`, `Privacy`, `Text recognition`, `Search and index`, `Inference`, `Performance`, `Security`, `IPC and MCP`, `Storage`, `Retention`, `Logs`, `Cloud describe`, `Models`, `Update`) with exact `Segoe Fluent Icons` glyphs; `240px` left rail when width `>= 860px` and `48px` top tab strip with bottom accent pill + `"..."` overflow `MenuFlyout` below `860px` (`settings_narrow`); `--page settings:<group>` routes directly to any group.
- **All 16 settings groups (`SettingsPage.xaml(.cs)`, `SettingsSchema.cs`)**: Every setting key ported with verbatim `Resources.resw` labels, descriptions, choices, warning `InfoBar`s, gating chains (`replay.scalePercent`, `privacy.nsfwDetectorThreshold`, `privacy.nsfwGpuAdapter`, `privacy.searchHistoryMax`, `privacy.redactNames`/`redactAddresses`, `ocr.*`, `inference.gpuAdapter`, `ipc.*`, `ai.*`), and live inline + save-time validation (including `ipc.defaultResults <= ipc.maxResults`, reserved `ipc.pipeName` prefixes, absolute path checks, and regex rules).
- **Controls & secret cards**: `ReadOnlyBool`, `FluentToggleSwitch` (`On`/`Off` + Cloud describe danger confirmation `ContentDialog`), `FluentNumberBox` (`160×32` with compact up/down spin buttons), `FluentDropdownButton` + popup (including GPU `Adapter` choices from last benchmark), `TextBox`, `Path` + `Browse`, `IntList`, `StringListEditor` (`OutlinedListView` `max_h=248` + `"Add an entry"` + `"Add"` + `"Remove selected"`), `BenchLinkCard`, `BenchCard`, `PasswordCard` (with Set/Change/Remove `ContentDialog`s), `ApiKeyCard` (masked input, usage line, Save/Remove), and bottom dirty `Footer` bar (`"1 unsaved change"` / `"{N} unsaved changes"`, `"Discard changes"`, `"Save"`, closable `SaveBar`).
- **Models & Update pages (`ModelsPage.xaml(.cs)`, `UpdatePage.xaml(.cs)`)**: `920px` `PageStackStyle`, Minimal/Full/component downloads with disk-space confirmation `ContentDialog`, `Consolas` models folder path + Open/Refresh + manual install note; Update installed version, Check for updates, Last checked, status headline, Download & install confirmation dialog, and immediate-save `"Install updates automatically"` switch.
- **Shortcuts page (`ShortcutsPage.xaml(.cs)`)**: `PageStackStyle` with `"Shortcuts"` title, description, single `CardStyle` (`px=16, py=4`), all 7 global shortcut rows (`MinHeight=56`, top 1px row separators, `KeyChipStyle` chips or `"Not set"`, `"Change"` `72×32`, trash remove `38×27`), live key-combo recorder `ContentDialog` with clash/modifier validation and immediate save.
- **Confirmed sweep fixes**:
  - **S8-4 (Detail pane)**: Title row keeps capture title clamped to 2 lines (`max_h=38px`); long on-screen OCR text renders in a dedicated `"Text on screen"` section below metadata and Replay/Describe buttons so action buttons are never pushed out of view.
  - **S8-5 (Search window Ask view)**: `MainShell` notifies `LauncherView::on_settings_changed` on every Settings save / Home toggle even while the launcher window is hidden; Ask view reflects `ai.enabled` live and shows the WinUI `"Cloud chat is off"` + `"Open AI settings"` prompt when off.
  - **S8-9 (Search window locked state)**: Unlock panel sits in the body below the search bar row so the top-right Close button stays visible, clickable, and first in Tab order above Unlock.
  - **Timeline toolbar polish**: `NextDay` button stays enabled on today's date (safe no-op click matching WinUI) and the `20×20` `Busy` `ProgressRing` slot stays reserved so `MessageText` aligns to WinUI's exact horizontal offset.

### Deviations
- **Mock `Models` & `Update` data vs WinUI reference shots**:
  - *What*: WinUI's `MockAgent.cs` did not register `models`/`update` verbs, so WinUI's `settings_models.png`/`settings_update.png` showed `"Unknown command"` banners; GPUI's `MockAgent` implements `models_list`, `models_download`, `update_status`, and `update_check` so both pages display their real WinUI XAML cards and interactive flows.
  - *Why*: Matches the WinUI XAML specs (`ModelsPage.xaml`, `UpdatePage.xaml`) cleanly in mock mode without error banners.
  - *How close*: Exact card structure, typography, decimal MB/GB formatting, and confirmation dialogs from `ModelsPage.xaml(.cs)` and `UpdatePage.xaml(.cs)`.
- **FolderPicker on `Path` settings & `RegisterHotKey` probe on Shortcuts**:
  - *What*: Clicking `Browse` fills a mock folder path (no WinRT `FolderPicker`), and the Shortcuts recorder validates modifier/duplicate rules without calling global `RegisterHotKey` probing in mock mode.
  - *Why*: `br-ui` builds without WinRT picker dependencies and mock mode does not register system-wide hotkeys.
  - *How close*: Identical row layout, path validation (`IsAbsolutePath`), and shortcut recorder dialog flow.
