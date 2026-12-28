# Bug sweep 25

Bug sweep 25 ran on 2026-12-28 against 0.8.0 (`v080` at `7a597ef8`). It had four parts: the 34 commits since sweep 24 (from `06745926`), the structure of the code, the tests, and the docs. Two Gemini 4 Neon agents read a frozen copy with the code graph, one for code and one for tests and docs. The coordinating session read the most changed files itself, checked every finding in the code and fixed them.

## Result

11 faults in new code: 2 high, 5 medium, 4 low. All are fixed in 0.8.0, and none was seen in the running app. The report of the agent rated A6 to A8 as medium and A9 as low; A6 and A8 were lowered, because the app repairs the result itself. O1 and A6 are in 0.7.1 too. Both are small, so 0.7.1 stays as it is.

| Part | Found | Done |
|---|---|---|
| New code | 11 faults | All fixed, 7 with a new or stronger test |
| Long files | 65 files over 1,500 lines | The 7 longest are split |
| Tests | 19 findings in 3,661 tests | 4 tests for old fixes added, 5 reasons added or corrected, 7 tests wait for a decision |
| Docs | 21 findings | 20 fixed, 1 was no fault |

## Faults in new code

| Id | Severity | Versions | Symptom | Cause | Fix |
|---|---|---|---|---|---|
| A1 | High (privacy) | 0.8.0 | In an Arabic, Persian or Urdu line with brackets, a card number with hyphens was stored backwards, so it was not hidden. | The check of the reading order compared mirrored brackets with unmirrored ones and dropped the right order. | The check mirrors them too (`direction.rs::on_screen`). |
| A2 | High (privacy) | 0.8.0 | Something deleted between "Go back" and the restart was there again when the earlier history could not be opened at the start, for example because of its passphrase. | The start went on with going back after the delete had failed, and dropped the list of deletes. | The restored history stays, the list is kept, and a message asks to go back again. |
| A3 | Medium | 0.8.0 | With Windows text recognition on, the benchmark suggested BetterRecall OCR with the time of Lite, although the slow full model would have run. | The choice of the engine used the row that is only offered. | Moving to BetterRecall OCR counts only the model that will run. |
| A4 | Medium | 0.8.0 | In BetterRecall Lite, choosing "Automatic" after the full model switched to OCR Lite without a question. | The question compared the text of the setting, not the model it stands for. | Every way to Lite asks. |
| A5 | Low | 0.8.0 | Test installations of 0.8.0 did not find older captures by the other form of an Arabic letter. | The number of the word index was not raised with the new rules. | Raised to 3, so the index is built again. An update from 0.7.1 builds it anyway. |
| A6 | Low | 0.7.1, 0.8.0 | Setup that was cancelled before its first download replaced the list of models that the app had already loaded. | The folder was taken over before the check for a cancel. | The check comes first. A cancel during a download still means loading them again. |
| A7 | Medium | 0.8.0 | With the dictionary of OCR 2.0 missing, no screen was read, although OCR Lite was complete. | Only the model file was checked, not its dictionary. | Both are checked, for the fallback too. |
| A8 | Low | 0.8.0 | After the benchmark, the other models were placed as if OCR Lite ran. | The balance was not worked out again when the full model stayed. | It is worked out again with the full model only. |
| A9 | Low | 0.8.0 | The Models page showed too small a download for OCR 1.0 to 2.0. | A file with a new content but the old length was not counted. | Counted. |
| O1 | Medium (privacy) | 0.7.1, 0.8.0 | Card, phone and other private numbers in Arabic, Persian or Indic digits were not hidden. | The rules knew only 0 to 9. | Digits of all scripts are read as 0 to 9 (`text_redaction.rs::ascii_digits`). `0287a3c1` |
| O2 | Medium (privacy) | 0.8.0 | After a restore, one refused delete kept all later ones from the earlier history, and going back failed. | It stayed first in the list for good. A list that could not be read for a moment was also written over. | It is dropped, and reading is tried again. `0287a3c1` |

The commits: `0287a3c1` (O1, O2), `30730c58` (A1 to A9 and the tests), `37b02ffc` (split), `69ea2285` (unused and duplicate code), `23c1a1a9` (docs).

A7 and A8 have no test of their own: they need the real models. A5 and A9 have none either.

## Structure

`Scripts/audit.py long` lists the long files. The seven longest had between 5,300 and 11,200 lines, most of it in one `impl` block. Parts that belong together moved to child modules. A script did it and compared every line before and after; nothing but the place and the visibility changed.

| File | Before | After | New parts |
|---|---|---|---|
| `br-agent/src/host/agent_host.rs` | 11,205 | 5,510 | 12 |
| `br-ui/src/views/settings.rs` | 8,041 | 3,115 | 8 |
| `br-core/src/ipc/command_processor.rs` | 6,956 | 3,063 | 8 |
| `br-agent/src/host/gate/engine.rs` | 6,552 | 3,396 | 4 |
| `br-worker/src/engine/real.rs` | 6,081 | 2,481 | 4 |
| `br-ui/src/fluent/controls.rs` | 5,311 | 2,285 | 5 |
| `br-core/src/store/encrypted_store.rs` | 5,303 | 1,787 | 7 |

No file lost or gained a line of logic in the split; only visibility, `mod` and `use` lines changed.

- **Removed:** 14 constants and functions that nothing used.
- **Merged:** the Windows language lookup of the agent and Setup, the lookup of a file's real path, the memory reading of the agent, the merge of two undo steps, and the table from device to runtime. The two copies of that table had already drifted apart: only one knew the short name `dml`.
- **Left for later:** functions that only their own tests use, two more duplicates around graphics cards and Windows Runtime, and ten functions between 276 and 1,211 lines. They are in the [0.8.0 plan](../versions/plan/v0.8.0-plan.md), section "Sweep 25".

## Tests

- **Reasons:** 4 helper tests had none, and one named an old model version. Corrected.
- **Added for old fixes that no test guarded:** update from 0.6.x with Recall Gate and HTTP on (sweep 20 B1), a rule that is off and called from outside (sweep 20 A3), a screenshot whose question is open while HTTP is turned off (sweep 20 A4), web pages and the local API (sweep 20 B3, B5). Each was seen to fail with the fix taken out.
- **Still without a test:** masking of single windows in a monitor screenshot (sweep 20 D1), closing the prompts of the Recall Gate and About pages on lock (sweep 24 E1, E2), and two protections of the processes against foreign code (0.7.0 F2, sweep 21 K16). They need a real window or a real process.
- **Waiting for a decision, because deleting a test needs approval:** three tests that cannot fail (`guard_prints_only_while_panicking`, `a3_write_job_zeroizes_payload_on_drop`, `ring_snapshot_drop_unlocks_with_original_length`) and four that repeat another test (`full_images_need_a_fresh_unlock_and_tools_and_approvals_persist`, `limit_is_about_3_2_tflops`, `openvino_default_layout_is_512_only`, `integrated_by_name_even_with_large_carve_out`).

## Docs

The README was the worst: it said that AI tools can only read and never return images, which has not been true since 0.4.2, and it gave an old version and an old update interval. Other pages named a setting value that is gone, a wrong default for automatic updates, a page "Update" that does not exist, and 0.8.0 as the start of emergency updates (it was 0.7.1). `Scripts/audit.py docs` now reports only paths and names that are really gone.
