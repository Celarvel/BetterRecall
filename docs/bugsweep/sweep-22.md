# Bug sweep 22

Bug sweep 22 ran on 2026-12-23 against the unreleased 0.8.0 development branch (`v080` at `54dd7ee1`, comparing `git diff v071..v080` after the 0.8.0 optimizations, deduplication merges, and the sweep 21 merges from `v071`), using six read-only agents covering Store (plus merge audit), Worker, Agent, UI, Setup, and Duplicates, followed by independent fix reviews (`review1`, `review-store`, and `review-dec-setup`).

## Result

The six sweep agents and their fix reviews found 26 confirmed issues across `v080` (with 5 also affecting the unreleased `v070` or `v071` branches): 0 high, 3 medium (`M2`, `S1`, `U1`, plus `R1` medium privacy found in the store fix review and fixed across all three branches), and 22 low/cosmetic items (counting 18 from the six sweep areas plus 8 review follow-ups `A1` to `A4`, `B1`, `B2`, `R2` to `R4`, with `M3`/`M4` overlapping `U3`/`U2`). Setup found 0 new bugs in 0.8.0. All findings except `U5` (later fixed in `f377dd23` on `v080`) were fixed on their target branches. As of 2026-12-26, 0.7.0 and 0.7.1 are finished, frozen, and in hand checks (not released), and 0.8.0 is in development (unreleased until at least 2027-01-08).

| Area | High | Medium | Low / cosmetic | Notes |
|---|---|---|---|---|
| Store + merges | 0 | 2 (`M2`, `S1`) | 5 (`M1`, `M3`, `M4`, `M5`, `S2`) | `M3`/`M4` overlap UI `U3`/`U2` |
| Worker | 0 | 0 | 2 (`W1`, `W2`) | `W1` also in `v070`/`v071` for `embed_image` |
| Agent | 0 | 0 | 4 (`AG1`, `AG2`, `AG3`, `AG-O1`) | `AG-O1` also in `v070`/`v071` |
| UI | 0 | 1 (`U1`) | 4 (`U2`, `U3`, `U4`, `U5`) | `U2`/`U3` match Store `M4`/`M3` |
| Setup | 0 | 0 | 0 | No bugs found in `v071..v080` diff |
| Duplicates | 0 | 0 | 1 (`D1`) | First half also in `v070`/`v071` |
| Fix reviews (`review-store`, `review1`) | 0 | 1 (`R1`) | 9 (`R2`..`R4`, `A1`..`A4`, `B1`, `B2`) | `R1` and `B1` also in `v070`/`v071` |

## Findings

### Store and merge audit (`M1` to `M5`, `S1`, `S2`, and `review-store` `R1` to `R4`)

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| M1 | Low | Core/store | When thinning failed for one day (disk full or busy file), `thin_done` was still recorded, skipping thinning for 24 hours. | Merge of `v071` error-keeping loop with 0.8.0 `thinning_done_locked` ran the done mark unconditionally after the loop. | Write `thin_done` only when no day failed. | `28bdf5c4` |
| M2 | Medium | Core/store | On a nearly full disk where FTS `optimize` failed after bulk delete or thinning, maintenance aborted early, leaving expired history, audit rows, chats, pause spans, set-aside files, orphan images, and un-reclaimed free pages. | Two 0.8.0 `migrate_fts(..)?` calls exited `run_maintenance_steps` immediately, breaking the `v071` continue-on-error rule. | Record the error with `keep_first` and continue maintenance instead of returning early. | `700a6e4b` |
| M5 | Cosmetic | Core/store | Duplicate `PRIVACY` comments remained in `fence_and_wipe_traces_locked`. | Both old and new comments kept during merge. | Remove the first duplicate comment. | `d353eacc` |
| S1 | Medium (privacy) | Core/store | During a bulk purge (>1,000 rows) of an app or site, another concurrent delete (such as the image filter dropping a capture) stole the purged IDs from `st.deleted` into a non-user notice, so a running export containing those rows was not cancelled. | `delete_bulk` released the lock between slices while accumulating deleted IDs in shared `st.deleted`. | Move each slice's deleted IDs out of `st.deleted` during `delete_bulk` and restore them before `take_notice_locked`. | `dad340ce` |
| S2 | Low (privacy) | Core/store | If a month file became damaged and was set aside after a bulk purge stopped (`PurgePending`) or between slices, finishing the purge deleted the DB rows without removing the `.damaged-` image file until retention expired. | Set-aside files were collected only at purge start, not inside `finish_stopped_purge` or each `delete_bulk` slice. | Collect and purge set-aside files per slice and inside `finish_stopped_purge`. | `1762c1a7` |
| Store opt (busy wait) | Low | Core/store | Retention slices (250 rows) and `finish_stopped_purge` started each slice with an empty `stuck` set, repeating full 5 s waits on a busy month file. | Missing shared `stuck` set across slices. | Share one `stuck` set across retention slices and stopped-purge slices. | `48bfb8b4` |
| R1 (store review) | Medium (privacy) | Core/store | Also in `v070` and `v071`: purging rows of a damaged month file left images in the `.damaged-` file once the next capture set it aside, until no captures remained in that month. | `purge` did not set an unopenable damaged month file aside before `set_aside_with`. | When a covered month file cannot be opened and `month_is_damaged` confirms damage, set it aside immediately so purge deletes it; also fixed follow-up `F1` (`5c970410`) so a good month file sharing another file's WAL is kept. | `87e4871f`, `5c970410` |
| R2 (store review) | Low | Core/store | Also in `v071`: thinning created a new `stuck` set per day, waiting 5 s per day (up to minutes) on one busy month file. | `thin_day_locked` allocated a fresh `stuck` set each day. | Pass the run's shared `stuck` set into `thin_day_locked`. | `2ff15d18` |
| R3 (store review) | Low | Core/store | A failing FTS `optimize` retried up to 3 or 4 times per maintenance run while holding the write lock. | `migrate_fts` ran after bulk retention, after thinning, and at run end. | Try FTS cleanup at most twice per maintenance run. | `7613672a` |
| R4 (store review) | Low | Core/store | A purge that stopped before deleting its first row raised no notice, leaving thumbnails, replay ring, and running exports untouched until maintenance. | Notice fired only when `rows_done` was true. | Raise the purge notice immediately when `pending` is set as well. | `cb8ccfe1` |

### Worker (`W1`, `W2`)

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| W1 | Low | Worker | Also in `v070`/`v071` for `embed_image`: when OCR and Whisper shared a device with the NSFW filter or image embedder under backlog, the two high-priority lanes alternated turns indefinitely and starved the low-priority filter/embedder (and `embed_text` behind it in Main lane). | `DeviceGate::enter` made low-priority callers wait whenever any high-priority caller was waiting; 0.8.0 `K8` moved `run_cnn_gate` onto `DeviceGate`. | Guarantee a waiting low-priority caller gets the device after at most one more high-priority turn (`low_is_next`), applied to `v071` and `v080`. | `5d97121e` |
| W2 | Low (hidden key) | Worker | With `inference.residencyEnabled = true` (off by default), loading OCR or Whisper while text embedding or NSFW was checked out could not evict those slots and left memory up to ~650 MB over budget until the next load. | Checked-out slots skipped eviction during load and were never evicted upon check-in. | Evict down to budget when a busy model returns from its run, and reserve room only for installed models. | `d24f0b5f` |

### Agent (`AG1` to `AG3`, `AG-O1`, and `review1` `A1` to `A4`)

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| AG1 | Low | Agent/scheduling | With `governance.gpuYield = off`, the first GPU read after a >60 s gap returned `None`, which `Governance::decide` treated as "GPU free" and ran a full batch even during a game. | 0.8.0 `K3` capped `CounterQuery::read` averaging at 60 s and returned `None` on the first sample after a gap. | Start measurement and return a short ~1 s defer instead of `None` after a gap. | `8a0864e9` |
| AG2 | Low | Agent/scheduling | One failed PDH GPU counter open at sign-in permanently disabled both GPU yield and GPU deferral for the entire agent process. | 0.8.0 shared `SharedQuery::Failed` cached failure forever for both callers. | Record failure time and retry opening counters after 60 s. | `8a0864e9` |
| AG3 | Low | Agent/Recall Gate | A PID whose path failed 3 reads was skipped for ~60 s even if that process exited and another program reused the PID, delaying or missing `app_open`. | `ProcWatch::diff` cached unreadable PIDs for 30 ticks without checking PID reuse. | Detect process replacement on a reused PID immediately (`2ebedf7c`) and fall back to the older query on any error (`faf5916e`). | `2ebedf7c`, `faf5916e` |
| AG-O1 | Low | Agent/Recall Gate | Also in `v070`/`v071`: if a process exited and another reused its PID inside a single 2 s tick, `ProcWatch` missed both `app_exit` and `app_open` and later reported exit with the old path. | Known PIDs were tracked without creation time. | Track process identity so a program taking over a PID is detected immediately. | `2ebedf7c` |
| A1 to A4 (review 1) | Low | Agent/scheduling | Partial counter open (engine open, memory missing) never retried; collect errors after a good open never reopened counters; PDH object list needed refresh; `reindex` turned 1 s `gpu-wait` into 5 s. | Follow-up gaps in `8a0864e9` `CounterQuery` and `reindex.rs`. | Retry when memory counter is missing, reopen after 60 s of collect errors, refresh PDH object list, and honor `decision.next_check` for `gpu-wait`. | `0e8ac749` |

### UI (`U1` to `U5`, matching Store `M3` and `M4`)

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| U1 | Medium | UI/replays | Returning to Replays after leaving the page or closing to tray left "Opening video stream..." stuck until Play or seek. | Merge `41374204` combined sweep 21 `G11` with 0.8.0 `D24`/`H33` on-demand timer, sending `seek_ms` without calling `start_ticking`. | Call `start_ticking` after `seek_ms` in `PlayerView::on_enter`. | `8806c2ed` |
| U2 (M4) | Low-medium | UI | If "Start BetterRecall" reached `NotTrusted` at 20 s and the untrusted agent later exited, the Start button stayed hidden until UI restart. | Merge `41374204` lost sweep 21 `G12`: early return when state was not `NotRunning` skipped `STARTING.end(run)`. | End the start flag in every timeout branch (`StartFlag::end`). | `d3385efa` |
| U3 (M3) | Low | UI | After a successful Start BetterRecall, if the user quit the agent within 20 s or started a second run, the old 20 s timer showed a false "Could not start BetterRecall." error. | `on_failed` ran without checking whether this run was still the active starting run. | Have `StartFlag::end(run)` return whether the run was still active and call `on_failed` only when true. | `d3385efa` |
| U4 | Low | UI/replays | With replay statistics (F2) shown, the 16 ms timer kept ticking (~60 wake-ups/s) even when the clip was parked or the window was hidden in the tray. | `PlayerView::needs_tick` checked statistics visibility without checking idle/parked state. | Count statistics only while the clip is active and not parked. | `8806c2ed` |
| U5 | Low (cosmetic) | UI/Timeline | Changing Windows time zone while Timeline stayed open left the hour chart and hour filter on the old time zone while tiles showed the new one. | `ItemKey::of` cached local hour on page load. | Skipped initially due to per-key scan cost, then fixed later on `v080` by reloading Timeline on time zone change. | `f377dd23` |

### Duplicates (`D1`, and `review1` `B1`, `B2`)

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| D1 | Low (privacy, rare) | Core/contracts | After a crash during a `rules.toml` save in 0.7.x followed by upgrading to 0.8.0, plain-text `rules.toml.tmp` stayed on disk forever and survived Delete everything; in 0.8.0, `rules.toml.<pid>-<n>.tmp` also survived Delete everything for up to 24 h. (First half also in `v070`/`v071`.) | 0.8.0 `F13` switched temp names to `<file>.<pid>-<n>.tmp` and skipped `<file>.tmp` in `sweep_home`; `GateGuard::delete_files` did not remove temp copies. | Remove all `rules.toml*.tmp` files during `GateGuard::delete_files` (`aa4ffe29` in `v071`, `20248df7` in `v080`) and sweep day-old `<known>.tmp` files from 0.7.x. | `aa4ffe29`, `20248df7` |
| B1 (review 1) | Low (privacy) | Agent/Recall Gate | Also in `v070`/`v071`: Delete everything running concurrently with a rule save could let the rule save publish `rules.toml` back to disk and into memory after deletion. | `purge_all` did not serialize against `rules_file` save. | Wait for any in-progress rule save and re-check `purged` under lock so deleted rules never reappear (`e5721169`, test `09a66173`). | `e5721169`, `09a66173` |
| B2 (review 1) | Low | Contracts/files | A file replacement failing with Windows error `1177` (`ERROR_UNABLE_TO_MOVE_REPLACEMENT_2`) was not retried and deleted the new temp file. | `is_half_replaced` omitted error `1177` (added `1175`/`1176` in `20248df7`). | Retry error `1177` in `is_half_replaced` as well. | `2bc9f969` |

Note: An additional design review (`review-dec-setup.md`) audited the 0.7.1 setup decisions `D-6` (`93e28947`, graphics adapter fallback) and `D-8` (`33152d68`, Setup theme handover) before merging into `v080`, flagging one merge hazard `M1` (duplicate vendored folder names `gpui_ce_windows` vs `gpui-ce-windows`) and low items `G1` to `G4` and `T1` to `T3` handled during the 0.7.1/0.8.0 integration.

## False alarms and rejected findings

- **Duplicates hardening note (`22/dup.md`)**: narrowing `atomic_file` retries to errors 5/32/33 caused failures only in a synthetic multi-writer stress test, while all real callers hold locks; retrying `1175`/`1176`/`1177` on the publish step was still added as hardening (`20248df7`, `2bc9f969`).
- **Setup (`22/setup.md`)**: 0 bugs found across the `v071..v080` Setup diff (`M1`, `F9`, `M2`, `C14`, `J6`, `M10`, `J14`, `J7`, `B25`, `F18`, `L14`, `F13`, `F5`, `F19`, `M8`, `D40`).
- **Store `L13` (`22/store.md`)**: noted that `L13` (in-memory FTS filter) was already superseded by the `v071` SQL filter query from sweep 21 `C2`, leaving no 0.8.0 change for `L13`.

## Left open or moved

All confirmed findings of sweep 22 and its fix reviews are fixed in code on `v070` (`R1`), `v071` (`D1`, `W1`, `B1`, `R2`), and `v080` (`M1`, `M2`, `M5`, `S1`, `S2`, `R3`, `R4`, `W2`, `AG1` to `AG3`, `AG-O1`, `A1` to `A4`, `U1` to `U5`, `B2`). Remaining known gaps noted in the sweep notes and `v0.8.0-plan.md`:

- **Damaged month file that opens then fails later** (low, noted in the sweep notes under `R1`): `R1` intentionally sets a month file aside only when it cannot be opened and `month_is_damaged` proves corruption, to avoid discarding still-readable images on a transient `DELETE` error.
- **Store test and hardware checks**: real full-disk, power-loss, real GPU/NPU load, and on-screen checks for 0.8.0 remain in [v0.8.0-plan.md](../versions/plan/v0.8.0-plan.md) section 5 (0.8.0 is unreleased until at least 2027-01-08).

## Lessons

- Merging a bug-fix branch (`v071`) into an optimization branch (`v080`) silently dropped or broke four fixes (`M1`, `M2`, `U1`, `U2`/`U3`) where both branches modified the same lifecycle code; auditing the post-merge diff explicitly caught every one of them.
- Moving an operation onto a priority-gated shared resource (`K8` moving `run_cnn_gate` onto `DeviceGate`) can expose latent starvation (`W1`) when two high-priority lanes run back to back.
- Changing atomic temporary filenames across versions (`F13` in `D1`) requires both cleanup sweeps and Delete everything to recognize both the old and new naming patterns.

## Sources

- [v0.7.0-plan.md](../versions/plan/v0.7.0-plan.md) (section 24)
- [v0.7.1-plan.md](../versions/plan/v0.7.1-plan.md) (section 3)
- [v0.8.0-plan.md](../versions/plan/v0.8.0-plan.md) (Status, section 4)
- [CHANGELOG-0.7.0-beta.md](../releases/CHANGELOG-0.7.0-beta.md), plus `CHANGELOG-0.7.1-beta.md` (branch `v071`) and `CHANGELOG-0.8.0-beta.md` (branch `v080`)
- Raw sweep 22 files (`22-overview.md`, `22/agent.md`, `22/dup.md`, `22/setup.md`, `22/store.md`, `22/ui.md`, `22/worker.md`, `22/review1.md`, `22/review-store.md`, `22/review-dec-setup.md`)
- Git commits: `28bdf5c4`, `700a6e4b`, `d353eacc`, `dad340ce`, `1762c1a7`, `48bfb8b4`, `87e4871f`, `5c970410`, `2ff15d18`, `7613672a`, `cb8ccfe1`, `5d97121e`, `d24f0b5f`, `8a0864e9`, `2ebedf7c`, `faf5916e`, `0e8ac749`, `8806c2ed`, `d3385efa`, `f377dd23`, `aa4ffe29`, `20248df7`, `e5721169`, `09a66173`, `2bc9f969`.
