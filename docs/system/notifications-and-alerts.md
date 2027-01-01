# Notifications and alerts

This page describes how BetterRecall tells the user what happened and what does not work.

## What it does

There are three ways: Windows notifications, banners in the main window and the text in the tray and status bar. Each kind of notification can be turned off. During full-screen games and presentations notifications wait and come as one summary. When a part of BetterRecall fails and something else takes over, the user gets one notification and a banner that disappears when the part works again.

## How it works

**One gate.** All notifications have an id and go through the same function. It decides: show, drop because the user muted it, or hold because of full screen. Messages of the panic key are always shown. Muting the notifications `privacy`, `developerMode` and `recallGate` needs an identity check.

| Id | When |
|---|---|
| `capturePaused`, `captureStalled` | Capture paused by itself or gets no pictures |
| `replaySaved`, `replayFailed` | Result of saving a replay |
| `privacy` | A protection was lowered or restored |
| `ocrDropped` | Screens are not saved because their text cannot be read |
| `fallbackOcr`, `fallbackWhisper`, `fallbackDevice`, `fallbackOther` | A fallback runs |
| `hardware` | The AI models need more than the PC may give them, or an update set the device choices to automatic (0.8.0) |
| `recallGate` | Messages about rules |
| `panic` | Panic key |
| `developerMode` | Developer Mode |
| `securityUpdate` | Update for a withdrawn signing key |
| `modelUpdate` | New models with an update |
| `updateAvailable` | New version (0.8.0) |
| `updateInstalled` | An update was installed and the app records again (0.8.0) |
| `updateFailed` | An update could not be installed, or the new version does not record; once per version (0.8.0). Setup uses it too when the new version does not start |
| `bypassHint` | A program was approved often (0.8.0) |

**Fallback list.** The agent keeps a list of parts that run on a fallback, with the time and the number of failures. The worker reports its own. The list is part of `status`, so scripts can read it. The same problem notifies again only if it ended and comes back after 30 minutes or more.

**Banners.** Each warning in the status has a code, for example `ocr-missing` or `audio-dropping`. The window program turns the code into a text with a button that helps. Some banners can be closed or hidden for 30 days. Banners about data that is not saved stay.

## Features

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Notification gate | `rust/crates/br-agent/src/host/agent_host/notices.rs`, `AgentHost::notify` | Every notification goes through one check: `notifications.muted`, then `notifications.quietFullscreen`. Panic messages are never held back. A click opens the matching page. |
| Notification click page | `rust/crates/br-agent/src/host/message_window.rs`, `ClickPages.clicked` | New in 0.8.0. A click opens the page of the notification that was shown last, because Windows does not say which one was clicked. |
| One notification at a time | `rust/crates/br-agent/src/host/message_window.rs`, `BalloonQueue` | New in 0.8.0. The next one is sent when the one on the screen is gone, at the latest after 5 minutes. The panic message goes first (`notify_first`). Before that, BetterRecall takes its own notifications off the screen and out of the notification centre (`tray_toast.rs`, `clear_own`). |
| Notification language | `rust/crates/br-agent/src/host/lang.rs`, `Lang.say` | New in 0.8.0. Notifications use the language of the app (`ui.language`). The tray menu and the tray tip use the same texts. |
| Update notice per start | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::update_notice_tick_with` | New in 0.8.0. One update notification per start, after the first run is done. |
| Security update notice | `rust/crates/br-agent/src/host/agent_host/updates.rs`, `AgentHost::flush_security_notice_with` | Tells the user once per version that an update for a withdrawn signing key loads over a metered connection. |
| Held notifications summary | `rust/crates/br-agent/src/host/agent_host/notices.rs`, `AgentHost::flush_held_notifications` | Notifications held during full screen become one summary with their number. |
| Memory protection alerts | `rust/crates/br-agent/src/host/agent_host.rs`, `isolation_alert_states` | Three protections raise an alert when they cannot be turned on. Other steps are only logged. |

### Capture

| Feature | Code entry point | Notes |
|---|---|---|
| OCR failure drop alert | `rust/crates/br-agent/src/host/agent_host.rs`, `ocr_failure_warning_code` | Warns when text recognition fails again and again, or when it still loads after 5 minutes. |

### Rule engine

| Feature | Code entry point | Notes |
|---|---|---|
| Local AI fallback alert | `rust/crates/br-agent/src/host/fallbacks.rs`, `note_local_ai` | Alert after 3 failures in a row of the local AI server. |
| Fallback registry | `rust/crates/br-agent/src/host/fallbacks.rs`, `set` | The list of parts that run on a fallback, shown in `status`. One notification and one banner until it works again. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Hidden notice ids | `rust/crates/br-contracts/src/notices.rs`, `without` | New in 0.8.0. The ids of banners that the user closed for good. |
| Notification catalog | `rust/crates/br-contracts/src/notifications.rs`, `NOTIFICATIONS` | 17 notification ids (0.7.1: 16). |
| Ui.noticesSnoozed | `rust/crates/br-contracts/src/settings.rs`, `UiSettings.notices_snoozed` | Banners that are hidden until a date. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| Update dot on taskbar | `rust/crates/br-ui/src/platform/update_dot.rs`, `apply` | New in 0.8.0. The dot on the taskbar icon while an update waits. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Text recognition warning codes | `rust/crates/br-agent/src/host/agent_host.rs`, `ocr_missing_code` | Codes for text recognition that is missing, failing or off, with and without saving. |
| Text recognition off warning | `rust/crates/br-agent/src/host/agent_host.rs`, `ocr_off_warning` | Banner while `ocr.enabled` is off but redaction is on. |
| Not saving status text | `rust/crates/br-ui/src/mock/types.rs`, `status_state_parts` | "Not saving" on Home and in the status bar. |
| Fallback banners | `rust/crates/br-ui/src/views/shell.rs`, `fallback_banners` | One banner per part that runs on a fallback. |
| Notice snooze | `rust/crates/br-ui/src/views/notices.rs`, `snooze` | A banner can be hidden for 30 days. A new reason shows it again. |
| Notifications settings page | `rust/crates/br-ui/src/views/settings_schema.rs`, `SUB_CATEGORIES` | One switch per notification. |
| Update banner | `rust/crates/br-ui/src/views/shell.rs`, `update_bar_texts` | New in 0.8.0. A banner on every page while an update waits. |
| Readable names banner | `rust/crates/br-ui/src/views/shell.rs`, `names_banner` | New in 0.8.0. A banner while names cannot be hidden because the model is missing. |

## Settings

See `notifications.*` in [settings](settings.md).

## Known limits

- Windows does not tell BetterRecall which notification was clicked. An old one in the notification centre opens the page of the newest one.
- The Do not disturb mode of Windows is handled by Windows. BetterRecall does not hold notifications for it.
