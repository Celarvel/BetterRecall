# Bug sweep 18

Bug sweep 18 ran on 2026-12-19 against BetterRecall 0.6.0-beta (branch `v060`, after Recall Gate landed) as a read-only full-codebase sweep in slices covering every crate, checking past fixes for regressions and searching for new bugs, with each finding verified against the code before fixing.

## Result

The sweep fix commit (`6197bac3`) landed 20 confirmed findings across Recall Gate, audio/capture, core/contracts, UI, and worker (plus 2 tester-log fixes from the same day, and one Recall Gate Review follow-up in `ce0d0ead`). Severity counts were not recorded in the commits or [v0.6.0-plan.md](../versions/plan/v0.6.0-plan.md). All findings shipped in 0.6.0-beta (released).

## Findings

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| S18-1-01 | Unknown | Agent/audio | A scoped purge cleared `denied_now` and allowed denied audio into the fresh replay ring for up to 100 ms. | `clear()` reset the live `denied_now` flag along with history. | Use `clear_history` so scoped purge preserves the live `denied_now` state. | `6197bac3` |
| S18-1-02 | Unknown | Agent/audio | WebView2 audio from an application denied by folder (`privacy.denyPathPrefixes`) was neither muted nor blocked. | Audio meter checked only the `msedgewebview2.exe` executable path. | Resolve `host_pid` and check the host application's path against deny rules. | `6197bac3` |
| S18-1-06 | Unknown | Agent/capture | Flushed keyframes were still popped by `drain_governor` and counted in dropped/WebP/overdraft statistics and logs. | Flushed items remained in the queue until `next_job`. | Drop flushed items via `discard_where` so the governor never counts them. | `6197bac3` |
| S18-2-01 | Unknown | Agent/Recall Gate | Rules with a `started` trigger ran at logon even while the store was locked. | Lock state was not initialized before firing `Started` events. | Initialize lock state before `Started` and hold `started` rules while locked until the first lock tick. | `6197bac3` |
| S18-2-02 | Unknown | Agent/Recall Gate | Editing an already-approved powerful rule kept its rule name and saved without Review or presence confirmation. | Presence check compared rule names only. | Compare steps, trigger, and `while_locked` in `RuleSet::presence_changes` so editing a powerful rule requires presence and Review. | `6197bac3` |
| S18-2-04 | Unknown | Agent/Recall Gate | Path tricks such as trailing dots or `..` segments in `write_path` bypassed `gate.protectSystem`. | `write_path` checked raw unnormalized paths. | Fold and canonicalize write paths before checking `protectSystem`. | `6197bac3` |
| S18-2-05 / S18-3-02 | Unknown | Agent/Recall Gate | UTF-16BE `.ps1` scripts were read as UTF-8 containing NUL bytes, so the `protectSystem` scanner saw nothing. | `read_capped` assumed UTF-8 only. | Decode UTF-16BE (and UTF-16) scripts in `read_capped` before scanning. | `6197bac3` |
| S18-2-06 / S18-3-07 | Unknown | Agent/core/Recall Gate | Turning on `while_locked = true` in TOML or using `gate run-locked` while `ipc.workWhileLocked` was off weakened the lock with no presence check. | Neither `while_locked` edits nor `gate run-locked` required presence confirmation. | Require presence when `while_locked` turns on in TOML (`RuleSet::presence_changes`) and when `gate run-locked` is called while `ipc.workWhileLocked` is off. | `6197bac3` |
| S18-2-07 | Unknown | Agent/Recall Gate | `gate run ... start (capture:<app>)` wrote executable names into agent logs. | App name was formatted into the run log line. | Drop app names from gate run log lines. | `6197bac3` |
| S18-2-08 | Unknown | Agent/Recall Gate | `capture.text_contains` triggers never matched anything. | Capture events passed `None` for capture text. | Pass the redacted capture text into `capture_event`. | `6197bac3` |
| S18-2-10 | Unknown | Agent/Recall Gate | When no rules had ever been saved, a planted `rules.toml` stayed active instead of being quarantined. | `restore_last_good` returned `Ok(None)` and left the planted file in place. | Set aside an unexpected `rules.toml` when nothing was ever saved and show its own notice. | `6197bac3` |
| S18-3-01 | Unknown | Core/Recall Gate | `purge all` left `rules.toml` and its guard intact, so the next start with a new key rejected the file as tampered. | `purge all` did not delete Recall Gate rule files and guards. | Delete the rules file and its guard during `purge all` and restart an empty engine. | `6197bac3` |
| S18-3-03 / S18-2-03 | Unknown | Agent/Recall Gate | Non-ASCII paths in `gate.writeFolders` panicked the agent. | Prefix check sliced `&f[..13]` by byte index, splitting a multi-byte UTF-8 character. | Use `f.get(..13)` instead of byte-index slicing. | `6197bac3` |
| S18-3-04 | Unknown | Worker/memory | A forgotten failed Whisper GPU pipeline was marked freed, under-counting residency by about 850 MB. | Residency released the slot when the pipeline was intentionally leaked (`std::mem::forget`) to avoid a driver crash. | Keep the forgotten Whisper pipeline counted in residency. | `6197bac3` |
| S18-4-01 | Unknown | UI | The locked-notice ID `gateLocked` / `gate-locked` failed `ui.noticesHidden` validation, so OK never persisted and Turn off never ran. | Notice ID was missing from the allowed `ui.noticesHidden` list. | Allow the `gateLocked` notice ID in validation. | `6197bac3` |
| S18-4-03 | Unknown | UI | Starting BetterRecall or pressing the search hotkey hid a shown but inactive search window instead of focusing it. | Toggle hid whenever the window was shown, even if inactive. | Hide only when the search window is both shown and active; otherwise focus it. | `6197bac3` |
| S18-4-04 | Unknown | Contracts/logging | In crash-line redaction, a quoted path ending with `\` swallowed the closing quote and let the following quoted string leak unredacted. | Escape check treated a trailing backslash before a closing quote as escaping the quote. | Handle trailing backslashes before closing quotes properly in crash-line redaction. | `6197bac3` |
| S18-LA-01 | Unknown | Agent/Recall Gate | Joined string literals (`'HK'+'CU:'`), `Join-Path` to BetterRecall data, `$env:ComSpec`, and `.cmd`/`.bat` programs bypassed `protectSystem`. | Static scanner checked only simple unjoined literals and missed `.cmd`/`.bat` and shell variables. | Detect joined literals, `Join-Path` BetterRecall paths, `$env:ComSpec`, and `.cmd`/`.bat` program paths in `protectSystem`. | `6197bac3` |
| S18-LB-07 | Unknown | Core/security | Guarded keys added in 0.6.0 (`gate.*`) that were missing from an older `settings-guard.json` snapshot accepted whatever value sat in `settings.json` instead of comparing against defaults. | Missing keys in older guard snapshots skipped comparison. | Compare guarded keys missing from older snapshots against their safe defaults. | `6197bac3` |
| UI (unnumbered in commit) | Unknown | UI | On lock, Recall Gate UI state remained visible; notice timer ran off the Gate page; Escape in Review dropped TOML edits; run-while-locked toggle did not retry after presence confirmation. | Missing lock reset, page-scoped timer, Review Escape preserve, and presence retry wiring. | Clear Gate view on lock, run notice timer only on the Gate page, preserve TOML on Review Escape, and retry run-while-locked with presence. | `6197bac3` |
| Gate Review (follow-up) | Unknown | UI/Recall Gate | Review truncated commands at 120 characters and allowed bidi overrides or zero-width characters to visually spoof shown paths and commands. | `one_line` cut at 120 characters and filtered only `is_control`. | Show full text up to 8,000 characters (keeping first and last 3,000 with a hidden-count note when longer), scroll the Review list, and render hidden Unicode characters (`is_hidden_char`) as `[U+XXXX]`. | `ce0d0ead` |

Note: Commit `6197bac3` also included two tester-log fixes from 2026-12-19 outside the code sweep itself: dropping repeated `WM_HOTKEY` search presses within 400 ms (`HotkeyRepeatFilter`), dropping game names from the GPU yield log line, and hiding the informational `capture-wgc` banner from Home (kept in Diagnostics only).

## False alarms and rejected findings

None recorded in [v0.6.0-plan.md](../versions/plan/v0.6.0-plan.md) or commit `6197bac3`.

## Left open or moved

- **Sweep 18 `S18-LB-07` interaction on 0.7.0 upgrade**: comparing guarded keys missing from an older guard snapshot against defaults later interacted with 0.7.0's new guarded `gate.enabled` and `integrations.http` keys during upgrade from 0.6.x, which was caught as high-severity finding `B1` in sweep 19 (0.7.0) and fixed in `ac4e868c`.
- **Recall Gate 48-hour soak test**: scheduled after sweep 19 (0.6.0 UI) on a slow test PC (i5-7500), listed under "Needs testing" in [v0.6.0-beta-release-notes.md](../releases/v0.6.0-beta-release-notes.md).

## Lessons

- Security checks on newly added features (Recall Gate TOML rules, `protectSystem` scanning, and Review display) need canonical path checks, multi-encoding script decoding, and visible rendering of hidden Unicode characters (`S18-2-04`, `S18-2-05`, `S18-LA-01`, `ce0d0ead`).
- Intentionally leaked resources (such as a failed GPU Whisper pipeline left unfreed to avoid a driver crash) must remain accounted for in the memory residency budget (`S18-3-04`).

## Sources

- [v0.6.0-plan.md](../versions/plan/v0.6.0-plan.md) (section 3.1)
- [v0.6.0-beta-release-notes.md](../releases/v0.6.0-beta-release-notes.md)
- Git commits on `v060` / `main`: `6197bac3`, `ce0d0ead`.
