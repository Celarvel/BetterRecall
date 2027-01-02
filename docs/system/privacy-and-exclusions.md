# Privacy and exclusions

This page describes what BetterRecall never saves, how it hides private values and how these protections are guarded.

## What it does

Programs, folders and window titles can be excluded. Password managers, remote desktop programs and Windows sign-in windows are excluded from the start. Private browser windows and windows that forbid screenshots are skipped. Passwords, card numbers, IDs and birth dates are covered in the image and removed from the text. Mail addresses, phone numbers, names and street addresses can be added. Lowering a protection needs Windows Hello or the unlock password.

## How it works

**Window check.** The agent checks all visible windows after every change, also when only a title changes to an excluded one, and twice a second. If an excluded window is visible, no image of that screen is saved, and the window is black in the replay. The check is repeated right before the copy and must not be older than 1 second. A window that was just closed or moved stays masked for half a second. If a check fails, the screen counts as excluded.

**Redaction.** It happens before anything is written:

1. The worker reads the text with the position of each word.
2. Fixed patterns find cards, IBAN, IDs, dates, mail addresses and phone numbers. Check digits remove false hits. Card numbers in Arabic and Persian digits are found by length and groups alone, because text recognition misreads some of these digits. The name model finds the rest.
3. Password boxes are found through the accessibility interface of Windows, without reading the screen.
4. The places become black in the image, and the text loses the characters.

**No text recognition, no picture.** If redaction is on and the text cannot be read, the screen is not saved and the replay is black. In 0.7.1 this is always so. In 0.8.0 the user can turn it off with `privacy.requireTextRecognition`.

**Unread screens.** In the replay a screen is black until it has been read once. After the user turns on more redaction, the running replay becomes black and the screens are read again.

**Protected settings.** 77 settings can lower privacy. A change that lowers one needs an identity check that is at most 60 seconds old. The agent keeps signed copies of these values in the data folder and in the database. If another program changes `settings.json`, the signed values come back and the user is told. Every such event is written to `privacy.log`, in which each line contains the hash of the line before.

## Features

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Unread screens across restarts | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::sync_screens_unread` | New in 0.8.0. Screens whose text was not read before a restart stay black in the replay until they are read. |

### Capture

| Feature | Code entry point | Notes |
|---|---|---|
| Fail closed without text recognition | `rust/crates/br-agent/src/capture/keyframe_pipeline.rs`, `KeyframePipeline::no_text_reader` | Without working text recognition no screen is saved and the replay is black, if text redaction is on. Since 0.8.0 `privacy.requireTextRecognition` (on by default) controls this. |
| Screens read again after OCR change | `rust/crates/br-agent/src/host/agent_host/replay.rs`, `AgentHost::text_reader_changed` | After a change of `ocr.engine`, `ocr.device`, `ocr.languages` or `inference.laptopMode` the screens are read again. |
| Replay blackout after new redaction | `rust/crates/br-agent/src/capture/capture_service.rs`, `CaptureService::black_out_replay` | When the user turns on more redaction, all pictures in the running replay become black. Sound and length stay. |
| Hidden monitors until read | `rust/crates/br-agent/src/capture/keyframe_pipeline.rs`, `KeyframePipeline::hide_until_read` | After such a change each screen stays black in the replay until a new read of it is accepted. There is no time limit. |
| Unread monitors black in replay | `rust/crates/br-agent/src/capture/capture_service.rs`, `CaptureService::unread_rects` | Every screen that was not read is black as a whole: at start, after a display change and after a restart of the worker. |
| Replay audio mute | `rust/crates/br-agent/src/capture/capture_service.rs`, `CaptureService::replay_mute_now` | Replay sound is silent while an excluded app is in front or can be heard in the background. |

### Window checks and redaction

| Feature | Code entry point | Notes |
|---|---|---|
| Guardrail window scan | `rust/crates/br-agent/src/guardrails/service.rs`, `GuardrailService::start` | Follows window changes, looks for password boxes and holds screens that were not checked yet. |
| Deny-list & display affinity | `rust/crates/br-agent/src/guardrails/policy.rs`, `GuardrailPolicy::evaluate` | Skips excluded programs, folders and titles, windows that forbid screenshots, and private browser windows (`privacy.denyProcesses`, `privacy.denyPathPrefixes`, `privacy.denyTitlePatterns`, `privacy.honorDisplayAffinity`). |
| Grab approval recheck | `rust/crates/br-agent/src/guardrails/service.rs`, `GrabApproval` | The check of the window in front is repeated before the screen is copied and before it is passed on. It is valid for at most 1 second. |
| Denied window trail | `rust/crates/br-agent/src/guardrails/service.rs`, `DeniedTrail` | The last place of an excluded or private window stays masked for 500 ms after it moves, closes or is minimised. When it is minimised, hidden or shown again, all screens are masked for that time. |
| Window shown without focus | `rust/crates/br-agent/src/guardrails/service.rs`, `GuardrailService::on_window_shown` | A window that opens without taking the focus is checked at once. An excluded window, or one that belongs to an excluded window, gets its mask immediately. A browser window gets a full check first. New in 0.7.0. |
| Shell thumbnail surfaces | `rust/crates/br-agent/src/guardrails/shell_surfaces.rs`, `ShellSurfaces` | While an excluded window exists, all screens are masked while Alt+Tab, Task View, Snap Assist or a taskbar preview is open, because these show small pictures of windows. No screens are saved during that time. A notification comes if this lasts longer than 30 seconds. New in 0.7.0. |
| Store app resolution | `rust/crates/br-agent/src/guardrails/window_inspector.rs`, `STORE_FRAME_CLASS` | Finds the real program behind the frame that Windows draws around Store apps. |
| Private browser badge detector | `rust/crates/br-agent/src/guardrails/browser_badge.rs`, `BrowserBadgeDetector::check` | Finds private windows by the badge in the browser frame (`privacy.browserBadgeDetection`). Also reads the site name. |
| Password field probe | `rust/crates/br-agent/src/guardrails/password_probe.rs`, `PasswordFieldProbe::find_for` | Finds password boxes on the screen and blacks them out. If a search fails, the last known boxes stay for up to 60 seconds. Since 0.8.0 the window behind a popup is searched too, classic password boxes are found by their window style, and long classic lists are left out ([why](../bugsweep/freeze-ui-automation.md)). |
| Windows that do not respond (0.8.0) | `rust/crates/br-agent/src/guardrails/ui_automation.rs`, `client`, `is_hung`, `timed` | The badge check and the password search give up after 1 second without a connection or 3 seconds without an answer, and skip a window that Windows reports as hung. While the password fields of a window are unknown for that reason, no screen is saved and the window is black in replays (reason `not-responding`). The same applies to the copy Windows shows in its place. After a search that ran into its limit the next one waits 5 to 30 seconds. Checks over 1 second are logged as "slow window check". |
| Redaction of private values | `rust/crates/br-agent/src/privacy/redactor.rs`, `Redactor::apply` | Finds card numbers, IDs, birth dates, addresses of web pages and mail, phone numbers and names. Covers them in the image and removes them from the text. |
| Replay pixel redaction masks | `rust/crates/br-agent/src/privacy/redaction_masks.rs`, `RedactionMasks::set` | Keeps the boxes to cover per screen and draws them into the replay picture. |

### Scheduling and link to the worker

| Feature | Code entry point | Notes |
|---|---|---|
| Redact older unread pictures | `rust/crates/br-agent/src/scheduling/reindex.rs`, `redact_picture` | Redacts pictures that were saved without a text check. The picture is replaced first, then the text and title. |

### Security, keys and callers

| Feature | Code entry point | Notes |
|---|---|---|
| Privacy settings HMAC guard | `rust/crates/br-core/src/settings_guard.rs`, `SettingsGuard::check_and_reconcile` | Signs the protected settings. If another program weakens them in the file, the signed values come back. |
| Shared text redaction patterns | `rust/crates/br-core/src/text_redaction.rs`, `string_spans` | The text patterns for capture and AI text: cards, IBAN, IDs, dates, labelled values. Since 0.8.0 also an IBAN with one lost digit, and a card number that has too few or too many digits because a long run of the same digit was misread and the spaces were lost (`wrong_run_spans`). A card number with a wrong digit elsewhere is not found, because its check digit no longer fits; this happens with very small or blurred text. |
| Privacy audit log | `rust/crates/br-core/src/privacy_log.rs`, `append` | `privacy.log`: every weakened or restored protection. Each line depends on the line before, so edits can be found. |

### Shared security rules

| Feature | Code entry point | Notes |
|---|---|---|
| Protected privacy settings | `rust/crates/br-contracts/src/privacy_guard.rs`, `weakened_keys` | 77 settings that can lower privacy (0.7.1: 73). Lowering one needs a fresh identity check. Marked in [settings](settings.md). |
| Setting names in notifications | `rust/crates/br-contracts/src/privacy_guard.rs`, `guarded_key_label` | Notifications use the same names as the Settings page. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Privacy.requireTextRecognition | `rust/crates/br-contracts/src/settings.rs`, `PrivacySettings.require_text_recognition` | New in 0.8.0. On by default. Off means that screens are saved without redaction while text recognition is missing. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| Window capture exclusion | `rust/crates/br-ui/src/platform/window.rs`, `apply_display_affinity` | `security.excludeOwnWindows`: BetterRecall windows cannot be captured by any program. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Redaction note while OCR off | `rust/crates/br-ui/src/views/protections.rs`, `text_reading_off_note` | Says what is still redacted without text recognition: titles, password boxes and speech. |
| Redaction limits banner | `rust/crates/br-ui/src/views/protections.rs`, `redaction_limits_bar` | A notice that redaction can miss things. It cannot be closed. |
| Protections list | `rust/crates/br-ui/src/views/protections.rs`, `protection_lines` | The list of active protections. Since 0.8.0 names are left out while their model is missing. |

## Settings

See `privacy.*` in [settings](settings.md). Protected keys are marked there.

## Known limits

- Redaction can miss text that is small, unusual or badly readable, and can hide harmless text. A notice in the app says so. Pause capture before showing passwords.
- Names and street addresses need the name model, which Lite does not have.
- Password boxes are found only in programs that report them to Windows.
- Another program with the rights of the user can change files of the user. The signed copies make this visible for settings, but they are no defence against malware.
