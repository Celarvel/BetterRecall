# User interface

The window program shows the search window, the main window and the small windows that ask for approval.

## What it does

The search window opens with a shortcut and closes after use. The main window has Home, Timeline, AI Ask, Replays, Recall Gate, AI assistants (MCP), Delete and export, and Settings with a search. A guide leads through the first start. The app has 10 languages, light, dark and high-contrast themes, and can be used with the keyboard and a screen reader. Since 0.8.0 the user guide is part of Settings.

## How it works

**No data of its own.** The window program has no key and does not open the database. It asks the agent through a pipe and gets changes as a stream. On a lock it drops all captured content that it shows.

**Library.** The windows are drawn with GPUI (community edition). A copy with fixes is in `rust/vendor/gpui-ce`. Controls that look like Windows 11 are in `rust/crates/br-ui/src/fluent`.

**One process.** The search window stays loaded, so it opens at once. The process ends with the agent. Approval windows are separate short processes.

**Pages.** Each page is one file in `rust/crates/br-ui/src/views`. The table of all settings with their page, name and limits is `settings_schema.rs` in the same folder.

**Texts.** English texts are in the code and are the keys of the translations. Where the shown English text differs from its key, it is in `rust/crates/br-ui/locales/en.json` (0.8.0). The other languages are in the same folder. A script finds missing translations, see [translations](../procedures/translations.md).

**Dangerous actions.** Allow buttons work only after half a second. Enter never confirms a dangerous choice.

**Test data.** In development builds, `--mock` starts the window with made-up data and without an agent. A signed release refuses it. The pictures in the README are made this way.

## Features

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Tray, hotkeys & OS window | `rust/crates/br-agent/src/host/message_window.rs`, `MessageWindow::run` | Tray menu, up to 7 global shortcuts, notifications, and the Windows messages for display, power, session and sign-out. A lost tray icon is added again every 10 seconds. |
| Failed hotkey retry | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::register_hotkeys_with` | A shortcut that another program holds is tried again once a minute. |
| Yellow dot drawing | `rust/crates/br-core/src/icon_dot.rs`, `with_dot` | New in 0.8.0. Draws the yellow update dot into the tray, window and taskbar icon. |
| Hotkey parser & formatter | `rust/crates/br-contracts/src/hotkey.rs`, `Hotkey::parse` | Reads and writes shortcut texts such as `Ctrl+Alt+P`. The agent and the window share it since 0.8.0. |
| Hotkey repeat filter | `rust/crates/br-agent/src/host/message_window.rs`, `HotkeyRepeatFilter::accept` | Drops a repeat of the same shortcut within 400 ms. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| UI entry & modes | `rust/crates/br-ui/src/main.rs`, `main` | Start modes: normal, approval window, "program asks often" (0.8.0), screenshot window and `--mock` with made-up data. |
| Launch argument parser | `rust/crates/br-ui/src/args.rs`, `LaunchArgs::parse_from_env` | `--settings`, `--replays`, `--page`, `--hidden`, `--motion` and options for screenshots. |
| Single-instance & activation | `rust/crates/br-ui/src/platform/events.rs`, `acquire_single_instance` | One window program per data folder. A second start passes its options to the first. |
| Non-blocking pipe client | `rust/crates/br-ui/src/agent/client.rs`, `AgentClient::send` | Slow work of the agent does not block Save or Cancel. After 2 seconds a second connection is used. |
| Busy vs not running | `rust/crates/br-ui/src/agent/client.rs`, `AgentClient::send` | Tells "busy" and "not running" apart. |
| Integration secrets client | `rust/crates/br-ui/src/agent/client.rs`, `WireAgentApi::set_integration_secret` | Sends secrets of integrations to the agent. Only names come back. |
| Status & removal subscriber | `rust/crates/br-ui/src/agent/subscription.rs`, `StatusSubscription::start` | Receives status, new captures and deletes as a stream. |
| Agent watcher & launcher | `rust/crates/br-ui/src/agent/pipe.rs`, `PipeAgent::start` | Starts the agent when it is not running and ends with it. |
| Internationalization | `rust/crates/br-ui/src/i18n.rs`, `apply_language_setting` | 10 languages, dates in the format of the region, fonts for Chinese, Japanese and Korean. Emoji are in colour since 0.8.0: the emoji font comes before the symbol font (`font_fallbacks`). |
| Motion tokens & animations | `rust/crates/br-ui/src/motion.rs`, `exit_frame` | Times and curves of all animations. |
| Stretch selection pill | `rust/crates/br-ui/src/motion.rs`, `pill_stretch` | The mark of the selected entry moves between entries. |
| Expander reveal | `rust/crates/br-ui/src/motion.rs`, `Reveal::track` | Rows open and close with an animation. |
| Live reduced motion | `rust/crates/br-ui/src/motion.rs`, `refresh_from_system` | Follows the Windows setting for animations while the app runs. |
| Animations setting | `rust/crates/br-ui/src/motion.rs`, `apply_setting` | `ui.motion`: system, full or reduced. |
| Navigation pane motion | `rust/crates/br-ui/src/fluent/nav_view.rs`, `FluentNavigationView` | Opens and closes the navigation on the left. |
| Off-thread shell open | `rust/crates/br-ui/src/platform/shell.rs`, `open_url` | Links and files open without blocking the window. |
| Main window maximized memory | `rust/crates/br-ui/src/platform/window.rs`, `note_main_maximized` | Remembers if the main window was maximised. |
| External editor pick | `rust/crates/br-ui/src/platform/shell.rs`, `external_editor` | Opens rules in Visual Studio Code, the default editor or Notepad. |
| GPUI library with fixes | `rust/vendor/gpui-ce/src/executor.rs`, `DeferWhileAppBorrowed` | The user interface library is part of the repository, with fixes listed in `rust/vendor/gpui-ce/PATCHES.md`. |
| Dialogs centred on window | `rust/crates/br-ui/src/fluent/controls/dialog.rs`, `WindowCentered` | New in 0.8.0. Dialogs are in the middle of the window. |
| Secret copy to clipboard | `rust/crates/br-ui/src/platform/clipboard.rs`, `copy_secret` | New in 0.8.0. A copied secret stays out of the clipboard history and is cleared after 60 seconds. |
| Highlight fill with text color | `rust/crates/br-ui/src/fluent/tokens.rs`, `FluentTheme::fill` | New in 0.8.0. Text and background of a highlight always change together, also in high contrast. |
| User guide source | `rust/crates/br-ui/src/wiki.rs`, `learn_more` | New in 0.8.0. "Learn more" links open the matching page of the user guide in the app. |
| Search by meaning | `rust/crates/br-ui/src/meaning.rs`, `MeaningBox::typed` | New in 0.8.0. Finds settings, guide pages and places in the docs of the Recall Gate Editor by meaning, 200 ms after the last key. At most 5 results. Each search sees only its own texts. |
| Short text & 10 best hits | `rust/crates/br-ui/src/short_search.rs`, `typed` | New in 0.8.0. Rules for short search words. The 10 best results come first. |
| One dark sheet behind a prompt | `rust/crates/br-ui/src/fluent/controls/dialog.rs`, `over_window`, `window_smoke` | A prompt is painted after everything else, on one sheet that darkens the whole window, title bar included. Parts of the window never darken themselves. `prompt_sheet_tests.rs` opens a prompt on each page it can reach with the keyboard and compares pictures. |
| Dialog focus trap & restore | `rust/crates/br-ui/src/fluent/controls/dialog.rs`, `dialog_focus_trap` | The Tab key stays inside an open dialog. The focus goes back afterwards. |
| Fluent & Catppuccin themes | `rust/crates/br-ui/src/theme.rs`, `apply_theme_setting` | `ui.theme`, `ui.catppuccinAccent`: Windows light and dark, high contrast, and 4 Catppuccin themes with 14 accent colours. |
| Dropdown keyboard navigation | `rust/crates/br-ui/src/fluent/controls/dropdown.rs`, `dropdown_key` | All lists can be used with the keyboard. |
| Open lists above banners | `rust/crates/br-ui/src/fluent/controls/dropdown.rs`, `render_popup_layer` | Open lists are drawn above banners and close on a click elsewhere. |
| Capture-excluded clipboard | `rust/crates/br-ui/src/platform/clipboard.rs`, `copy_text_excluded` | Copied captures stay out of the clipboard history and the cloud clipboard. |
| Dialog keyboard answers | `rust/crates/br-ui/src/fluent/controls/dialog.rs`, `render_content_dialog` | Escape closes. Enter confirms, but never a dangerous choice. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Main window shell & banners | `rust/crates/br-ui/src/views/shell.rs`, `MainShell::new` | Navigation, warning banners, lock and first start. Since 0.8.0 the "Long index queue" banner can be closed. It comes back only after the queue was short once. |
| Capture actions | `rust/crates/br-ui/src/views/capture_actions.rs`, `request_delete` | New in 0.8.0. Copy, save, delete and describe are the same in search, timeline and viewer. |
| Start BetterRecall action | `rust/crates/br-ui/src/agent/start.rs`, `start` | New in 0.8.0. The button "Start BetterRecall" in both windows. |
| Graphics adapter fallback log | `rust/crates/br-ui/src/graphics_log.rs`, `install` | If a graphics card fails, the next one is used, then software drawing. |
| Prompt Allow delay | `rust/crates/br-ui/src/prompt_guard.rs`, `AllowDelay` | Allow and Send buttons work only after the window was active for 500 ms. |
| Dialog epoch | `rust/crates/br-ui/src/views/presence.rs`, `DialogEpoch` | An answer that comes after Cancel or a lock is dropped. |
| Home dashboard | `rust/crates/br-ui/src/views/home.rs`, `render_home_page` | One state card with Pause, Lock and Panic, the feature switches, shortcuts and version. New layout in 0.8.0. |
| Home search and latest captures | `rust/crates/br-ui/src/views/home_recent.rs`, `HomeRecent` | New in 0.8.0. Search box, last searches, and the newest captures when `ui.homeLatest` is on. Everything is dropped when the history locks or the page closes. |
| Home feature switches | `rust/crates/br-ui/src/views/home.rs`, `FEATURES` | 9 switches for the main functions, the same as in Settings. The detail switches (AI Ask, integrations, IPC and so on) are only in Settings. |
| No-network guarantee state | `rust/crates/br-ui/src/views/notices.rs`, `guarantee_status` | The About page lists every function that can send data out of the PC and leads to its setting. Since 0.8.0 it says "Not available" with the reason, for example "Not available: cloud AI is on". |
| No-network integrations reason | `rust/crates/br-ui/src/views/notices.rs`, `integrations_reach_network` | Webhooks and Home Assistant as reasons. |
| No-network localhost API + screenshots reasons | `rust/crates/br-ui/src/views/notices.rs`, `local_api_on` | The localhost API and screenshots of rules as reasons. |
| Page reload when store opens later | `rust/crates/br-ui/src/agent/pipe.rs`, `StoreRetry` | Pages load again when the history opens later. |
| First page + reconnect load | `rust/crates/br-ui/src/views/shell.rs`, `MainShell::load_first_page` | A new window loads its page at once and again after a reconnect. |
| OOBE onboarding & What's new | `rust/crates/br-ui/src/views/onboarding.rs`, `start_mode` | Guided first start and the guide after an upgrade. Since 0.8.0 the first guide ends with the page "Ready": shortcuts, protections and a button that opens the search. |
| Capture consent view | `rust/crates/br-ui/src/views/consent.rs`, `ConsentView::new` | Consent before the first capture. |
| Categorized Settings shell | `rust/crates/br-ui/src/views/settings.rs`, `SettingsShellView::new` | Settings in categories (6 since 0.8.0, before 5) with a search over names, pages and descriptions. |
| Page keys & focus scroll | `rust/crates/br-ui/src/fluent/controls/dialog.rs`, `page_scroll` | New in 0.8.0. Page Up, Page Down, Home and End scroll. The focused control comes into view. |
| Scroll line | `rust/crates/br-ui/src/fluent/scroll_line.rs`, `scroll_y`, `scroll_x`, `scroll_xy`, `scroll_lines`, `scroll_line_across` | New in 0.8.0. The scroll bar of every scroll area except Home: an accent line with a knob to drag. `page_line` marks a full page: the knob always shows and there is no track. In vertical lists the knob shows near the mouse, or after a touch. |
| Performance and Quality Limit page | `rust/crates/br-ui/src/views/settings/pages.rs`, `render_performance_page` | Presets as tiles, one grid for plugged in and battery, and five quality values that can be changed (0.8.0). |
| Automatic balancing, hardware and limits | `rust/crates/br-ui/src/views/settings/hardware.rs`, `render_hardware_items` | On the same page: own use of each device, last move, next check, the order and switch of each device, limits, and all device choices under a closed "Advanced". Asks the agent every 2 seconds, only while the page is open (0.8.0). |
| Models page | `rust/crates/br-ui/src/views/models_page.rs` | Which models are used, then a card for each model to download and remove it. |
| Battery settings only with a battery | `rust/crates/br-ui/src/views/settings_schema.rs`, `has_battery` | Settings with `needs_battery` are left out on the pages and in the search. The rule editor does not offer the Power trigger for new rules (0.8.0). |
| Settings nav stays open | `rust/crates/br-ui/src/views/settings.rs`, `settings_fits_open_nav` | The navigation stays open while there is enough space. |
| Turn-on warnings | `rust/crates/br-ui/src/views/settings/warnings.rs`, `TurnOnWarning::for_change` | A dialog explains the effect of a switch before the identity check. |
| Settings page arrive hook | `rust/crates/br-ui/src/views/settings.rs`, `SettingsShellView::set_page_arrive` | Pages can load fresh data when they open. |
| Settings search related-only pages | `rust/crates/br-ui/src/views/settings_schema.rs`, `related_parent` | The search also finds pages without their own entry in the list. |
| Settings schema & routes | `rust/crates/br-ui/src/views/settings_schema.rs`, `resolve_route` | The table of all settings with their pages, names and limits. |
| Release notes viewer | `rust/crates/br-ui/src/views/release_notes.rs`, `load_notes` | Shows the release notes that belong to the version. Since 0.8.0 also the 10 versions before. |
| Shortcuts editor & probe | `rust/crates/br-ui/src/views/shortcuts.rs`, `ShortcutsView::new` | Records a shortcut and tests if it is free. |
| Donate prompt & Help | `rust/crates/br-ui/src/views/donate.rs`, `render_donate_dialog` | A request for support after an update, and at the earliest when the oldest capture is 7 days old. Since 0.8.0 it waits until the window knows whether BetterRecall is locked. "Report a problem" opens a GitHub issue. |
| User guide pages | `rust/crates/br-ui/src/views/help.rs`, `HelpView::arrive` | New in 0.8.0. The user guide inside Settings, with a tree and search. |
| What's new window | `rust/crates/br-ui/src/views/whats_new.rs`, `open` | New in 0.7.0. A window with the changes, once after an update. |

### User guide

| Feature | Code entry point | Notes |
|---|---|---|
| User guide pages & search | `rust/crates/br-wiki/src/lib.rs`, `find` | New in 0.8.0. The user guide is built into the program: 44 pages with search. |
| Markdown syntax tree | `rust/crates/br-wiki/src/markdown.rs`, `parse` | New in 0.8.0. Reads the small part of Markdown that the guide may use. |
| ASCII page text | `rust/crates/br-wiki/src/ascii.rs`, `page_text` | New in 0.8.0. Plain text for the command line, 80 columns by default. |

## Settings

See `ui.*` and `hotkeys.*` in [settings](settings.md).

## Known limits

- If no graphics card works, Windows draws the window in software. It is slower then.
