# Bug sweep 19

A UI and edge-case sweep on 2026-12-19 against BetterRecall 0.6.0-beta (branch `v060` at `ce0d0ead`). A code judge triaged it, and it was tested in Windows Sandbox and on a slow test PC (i5-7500).

## Result

The code judge triaged 38 findings across slices A, B, and C: 34 accepted, 4 downgraded (`S19-A-02`, `S19-A-06`, `S19-B-03`, `S19-C-03`), 0 rejected, 0 upgraded. After triage, the counts by severity were 1 high (`S19-A-01`), 9 medium, and 28 low. Follow-up sandbox and slow-test-PC passes found 11 more UI issues (`S19-T-01` to `S19-T-09`, `S19-O-01`, and 5 batch-1/batch-2 items). All confirmed items were fixed and shipped in 0.6.0-beta (released).

| Severity (triaged 38) | Count |
|---|---|
| High | 1 |
| Medium | 9 |
| Low | 28 |

## Findings

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| S19-A-01 | High | UI/security | Setting a new data-key passphrase on the unlock panel had no confirmation box and no 8 to 1024 character check, so a typo created a permanent unknown passphrase. | `NewPassphrase` rendered only `pass_input` and sent `unlock(secret)` without confirmation or length validation. | Show `confirm_input` with rule caption in `NewPassphrase` mode and validate length (8 to 1024) and match before calling `unlock()`. | `c2f92f07` |
| S19-A-02 | Low (downgraded) | UI/onboarding | Pressing Escape while Finish (`save_draft` / Hello) was running closed the wizard early, then `save_draft` emitted Done again and late errors landed on Home. | Escape handler was not gated on `finish_busy`. (Skip discarding choices was by design.) | Ignore Escape in onboarding while `finish_busy` is true. | `c2f92f07` |
| S19-A-03 | Medium | UI/privacy | A shown recovery code dialog (and password/presence dialogs) remained visible on Settings after locking or panic. | `Settings::on_locked_changed` cleared only `gate_view`, not `self.dialog`. | Drop recovery, password, presence, and passphrase dialogs and clear password inputs on lock, noting when a recovery code was cleared. | `c2f92f07` |
| S19-A-04 | Medium | UI/settings | Typing an integer above `i32::MAX` (such as `4294967297` in retention days) wrapped silently to `1` and saved. | `set_raw_text` parsed `i64` then cast `v as i32` before validation. | Keep out-of-range integer text as raw invalid text instead of truncating to `i32`. | `c2f92f07` |
| S19-A-05 | Medium | UI/accessibility | Explicit Light, Dark, and Catppuccin app themes ignored Windows High Contrast mode. | `apply_choice` checked system high contrast only for `"high-contrast"` and system theme. | Apply high contrast first whenever Windows accessibility high contrast is active, regardless of app theme. | `c2f92f07` |
| S19-A-06 | Low (downgraded) | UI/onboarding | Reopening onboarding while locked and changing a guarded setting hit "The store is locked." on the final page with no Unlock or Skip action. | Guarded settings fail while locked and onboarding had no unlock path. | Wait for unlock when starting onboarding while locked (`c2f92f07`, `952df6ae`). | `c2f92f07`, `952df6ae` |
| S19-A-07 | Medium | UI/onboarding | With Windows Hello available and no password set, picking the Password chip in onboarding hid the password form and failed at Finish. | Password form only rendered when both `!pw_status.set` and `!hello_available`. | Show the password form whenever unlock method is Password and no password is set. | `c2f92f07` |
| S19-A-08 | Medium | UI/accessibility | Open dropdown popups in Settings, Onboarding, Models, and Timeline did not respond to Up/Down/Home/End/Enter/Escape keys. | `dropdown_popup_div` wired mouse clicks only and callers passed `highlighted_idx: None`. | Track highlighted index and handle keyboard navigation on open dropdowns. | `c2f92f07` |
| S19-A-09 | Low | UI/accessibility | Selecting app Theme = High Contrast under a light Windows High Contrast scheme (Desert) still used dark mode styling. | `apply_high_contrast` hardcoded `is_dark = true`. | Derive `is_dark` from the Windows High Contrast background luminance. | `c2f92f07` |
| S19-A-10 | Low | UI/onboarding | If audio models became ready during onboarding, inserting the Audio step shifted the current page index. | `steps()` rebuilt dynamically while `self.page` stored a raw numeric index. | Keep the active onboarding step stable when the audio step appears. | `c2f92f07` |
| S19-A-11 | Low | UI/security | Password setup counted bytes instead of characters and omitted the 256-character maximum. | `settings.rs` checked `next.len() < 6` instead of `new_password_problem`. | Reuse `unlock::new_password_problem` (`chars().count()` in 6..=256). | `c2f92f07` |
| S19-A-12 | Low | UI/accessibility | The reset-settings and capture-border modal dialogs had no Escape handler, Tab trap, or initial focus. | Dialog layers lacked `on_key_down`, `trap_tab`, and initial focus. | Add Escape, `trap_tab`, and initial focus to both dialogs. | `c2f92f07` |
| S19-A-13 | Low | UI/onboarding | Clicking "Run the benchmark" on the last onboarding page while locked did nothing. | `navigate` returned early on locked data pages without setting `bench_after_unlock`. | Set `bench_after_unlock` in the locked navigation branch (and wait for unlock in `952df6ae`). | `c2f92f07`, `952df6ae` |
| S19-A-14 | Low | UI/i18n | Decimal boxes rejected comma separators (such as `12,5` under `de-DE`) with a misleading range message. | `set_raw_text` called `parse::<f64>()` directly without comma normalization. | Accept a single comma as decimal separator (`c2f92f07`) and display decimals with the locale separator (`952df6ae`). | `c2f92f07`, `952df6ae` |
| S19-A-15 | Low | UI | Long entries in Settings list rows clipped or collided with fixed 38 px row height. | Fixed `.h(px(38.))` without wrapping or ellipsis. | Allow list labels to wrap inside `min_h(38)` rows. | `c2f92f07` |
| S19-A-16 | Low | UI/CLI | `br-ui` usage text listed `--mock-onboarding 1-8|new` while the parser accepted `1-9|new`. | Usage string lagged behind added onboarding pages. | Update usage text to `1-9|new`. | `c2f92f07` |
| S19-B-01 | Medium | UI | Moving the search launcher to a second monitor with a different DPI mis-sized and mis-centered it. | Launcher sized with the old monitor's scale factor before moving to the target monitor. | Size from the target monitor's DPI (`GetDpiForMonitor`) and move before sizing (`c2f92f07`, `952df6ae`). | `c2f92f07`, `952df6ae` |
| S19-B-02 | Medium | UI | After 3 purge-confirmation rounds where captures kept arriving, Launcher, Timeline, and Danger zone silently closed the dialog without deleting or explaining why. | `PURGE_CONFIRM_ROUNDS` exhaustion returned silently in all three views. | Refuse with a message telling the user that more captures keep arriving and to pause capture and retry. | `c2f92f07` |
| S19-B-03 | Low (downgraded) | UI | Pressing Send in Launcher Ask when `can_send` was false cleared the typed query without sending. | Query input cleared before checking `can_send`. | Check `can_send` before clearing so unsent query text is preserved. | `c2f92f07` |
| S19-B-04 | Low | UI/replays | Starting a second replay export cancelled the first, and the first export's completion overwrote the second export's status banner. | `finish_live_export` updated the banner without checking export sequence number. | Allow one export at a time and check sequence before updating banners. | `c2f92f07` |
| S19-B-05 | Low | UI | Capture viewer spun forever when a keyframe fetch failed and no thumbnail was cached. | `busy` checked only `image.is_none()`. | Expose `keyframe_failed` and show "Image unavailable." instead of an endless spinner. | `c2f92f07` |
| S19-B-06 | Low | UI/Timeline | On a daylight-saving spring-forward day where local midnight did not exist (such as Santiago), Timeline showed `Invalid from.` and no cards. | `local_day_utc_bounds` fell back to `Local::now()` when midnight was missing. | Try the first valid local hour on that day before falling back. | `c2f92f07` |
| S19-B-07 | Low | UI | Launcher filter dropdown popups opened at hardcoded X coordinates and drifted off their buttons or past the window edge. | Hardcoded X offsets (`340`, `498`) instead of measured button bounds. | Anchor filter popups to measured button bounds clamped to window width. | `c2f92f07` |
| S19-B-08 | Low | UI | Copying an image in Launcher while a new search started showed a false "locked" message. | `locked || search_seq != copy_seq` shared one error message branch. | Split the locked error from the search-changed message. | `c2f92f07` |
| S19-B-09 | Low | UI/privacy | Timeline copy failures overwrote the day count with a sticky error, and a copy finishing right after lock still wrote to the clipboard. | Missing `copy_note` field and missing post-await lock check before clipboard write. | Use a separate copy note and re-check lock state before writing the clipboard. | `c2f92f07` |
| S19-B-10 | Low | UI | Clicking "Start BetterRecall" left `start_busy` stuck disabled if the spawned agent exited without connecting. | `start_busy` reset only on spawn error, not on timeout while `NotRunning`. | Add a timeout to reset `start_busy` if still `NotRunning`. | `c2f92f07` |
| S19-B-11 | Low | UI/replays | Navigating away from Replays or hiding the window cancelled an in-progress replay export. | `on_leave` called `cancel_export`. | Keep exports running across navigation and hide; cancel only on lock or explicit Cancel. | `c2f92f07` |
| S19-B-12 | Low | UI/privacy | Locking cleared Timeline, Replays, and Chat from memory, but left loaded Audit entries in RAM. | `drop_data_pages` did not call `audit_view.on_lock()`. | Clear audit entries in `drop_data_pages` on lock. | `c2f92f07` |
| S19-C-01 | Medium | UI/Danger zone | In Windows Hello mode, clicking Delete everything left the Delete and Cancel buttons active while deletion ran. | No `purge_all_busy` guard on `execute_purge_all`. | Add `purge_all_busy` to disable Delete and Cancel while deleting. | `c2f92f07` |
| S19-C-02 | Medium | UI/Models | Switching edition or precision downloaded models without checking free disk space, and retest showed the dialog used stale free space from when the page opened. | `render_edition_dialog` and precision switch omitted `has_enough_space`; dialogs reused stale list data. | Check free space and disable Confirm when insufficient (`c2f92f07`), and refresh free space whenever the dialog opens (`4f6fd924`). | `c2f92f07`, `4f6fd924` |
| S19-C-03 | Low (downgraded) | UI/Benchmark | Model download and reindex errors triggered from Benchmark were discarded. | Fire-and-forget async calls without awaiting results. | Await results and show errors in the benchmark result bar. | `c2f92f07` |
| S19-C-04 | Low | UI | Gate, Benchmark, and Models pages kept a stale "not running" error banner even after a later load succeeded. | `Ok` branches did not clear prior error banners. | Clear error banners when a load succeeds. | `c2f92f07` |
| S19-C-05 | Low | UI/privacy | Locking left Danger zone confirmation dialogs, typed "delete everything" phrase, and passphrase inputs open and populated. | `drop_data_pages` never notified `danger_view`. | Clear Danger zone dialogs and secret/phrase inputs on lock. | `c2f92f07` |
| S19-C-06 | Low | UI/Lite | In Lite edition (no replay shortcut shown), assigning `Ctrl+Alt+R` to Search failed with "Already used by Save instant replay". | `shortcut_used_by` checked hidden replay shortcuts. | Skip hidden shortcuts when checking conflicts in Lite. | `c2f92f07` |
| S19-C-07 | Low | UI | Non-cancel Windows Hello errors (such as timeout) displayed generic "cancelled" text. | `presence.rs` mapped every error except `HELLO_MISSING` to `Cancelled`. | Carry the friendly error text for non-cancel Hello failures across all callers. | `c2f92f07` |
| S19-C-08 | Low | UI/OS Integrity | Opening OS Integrity while the agent was stopped showed switch Off and "Not checked yet." with no error, and did not reload on reconnect. | `reload` ignored errors and kept default state; reconnect did not refresh. | Show error banner and disable toggle on error (`c2f92f07`), and reload on agent reconnect (`88f9bce4`). | `c2f92f07`, `88f9bce4` |
| S19-C-09 | Low | UI/MCP | Toggling MCP settings after presence confirmation did not refresh the MCP page state. | `presence_done` did not call `refresh`. | Refresh the MCP page after presence confirmation and bypass enable. | `c2f92f07` |
| S19-C-10 | Low | UI/diagnostics | Exporting logs failed when the agent was not running. | Export relied exclusively on the agent's `logs-export` IPC verb. | Fall back to packaging the logs folder plus UI diagnostics directly in the UI when the agent is stopped. | `952df6ae` |
| S19-T-01 | Unknown | UI | DirectX window creation failure left `br-ui` running with no window and no error. | Window creation error was not surfaced with process exit. | Show an error box and exit with code 3 on window creation failure. | `88f9bce4` |
| S19-T-02 | Unknown | UI | Border, reset, and recovery dialogs rendered semi-transparent instead of opaque. | Missing opaque dialog surface styling. | Make border, reset, and recovery dialogs opaque. | `88f9bce4` |
| S19-T-03 | Unknown | UI/CLI | Passing `--help`, `-h`, or `/?` to `br-ui` launched the app instead of printing usage. | Help flags were not parsed. | Parse `--help`, `-h`, and `/?` and print usage text. | `88f9bce4` |
| S19-T-04 | Unknown | UI/accessibility | Selected or highlighted rows in High Contrast used unreadable text colors. | Highlight rows did not use system `HighlightText`. | Use `HighlightText` for selected and highlighted rows in High Contrast. | `88f9bce4` |
| S19-T-06 | Unknown | UI/Danger zone | Delete everything asked for the wrong secret type when `unlockMethod=password` was combined with `keyProtection=passphrase`. | UI checked `keyProtection` before `unlockMethod`, opposite to the agent. | Check `unlockMethod=password` before `keyProtection` to match the agent. | `88f9bce4` |
| S19-T-07 | Unknown | UI/search | Website filter listed sites from all apps instead of narrowing to the selected app. | Website filter ignored active app selection. | Narrow website filter options by the chosen app. | `952df6ae` |
| S19-O-01 | Unknown | UI/accessibility | Tab escaped content dialogs (such as Models dialogs reaching Uninstall behind them), and recovery dialog, replay player, and viewer lacked Tab traps and focus restore. | Incomplete Tab trapping and missing focus restore on dialog close. | Trap Tab in content dialogs, recovery dialog, replay player, and viewer, and restore focus to the opener on close. | `88f9bce4`, `952df6ae` |
| Retest batches 1 and 2 | Unknown | UI | Timeline text filter was accent-sensitive; Add rule reused `new-rule`; auto-update caption clipped in High Contrast; Replace recovery code had no confirmation; Remove stayed enabled while locked. | Missing accent folding, name collision check, wrap, confirmation dialog, and lock disable. | Fold accents in Timeline filter, pick `new-rule-N`, wrap update caption (`11553908`), confirm before replacing recovery code, and disable Remove while locked (`312eb06f`). | `11553908`, `312eb06f` |

## False alarms and rejected findings

- 0 findings rejected by the code judge. In Windows Sandbox testing of `ce0d0ead`, `S19-A-11`, `S19-A-15`, `S19-C-09`, and `S19-A-09` did not reproduce as originally described (though `S19-A-15` showed hard clipping and `S19-A-09` had a valid alternate repro with app Theme = High Contrast + Windows Desert).

## Left open or moved

- All confirmed findings shipped in 0.6.0-beta. Hardware/sandbox-untestable checks (`S19-A-01` and `S19-A-07` with Windows Hello, `S19-B-01` multi-DPI monitors) were fixed in code without live sandbox repros.

## Lessons

- Lock and panic transitions in the UI must clear every view that holds sensitive dialogs or inputs (`S19-A-03`, `S19-B-12`, `S19-C-05`), not only primary data pages.

## Sources

- [v0.6.0-plan.md](../versions/plan/v0.6.0-plan.md) (section 3.2)
- [v0.6.0-beta-release-notes.md](../releases/v0.6.0-beta-release-notes.md)
- Raw sweep 19 files (`19-triage.md`, `19-tested.md`, `19-report.md`, `19-a.md` to `19-d.md`)
- Git commits on `v060` / `main`: `c2f92f07`, `11553908`, `312eb06f`, `4f6fd924`, `88f9bce4`, `952df6ae`.
