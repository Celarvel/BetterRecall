# Bug sweeps

A bug sweep is a planned search for faults through the whole code or a part of it. Each report lists every finding with its cause, fix and commit. How a sweep is done: [bug-sweep.md](../procedures/bug-sweep.md).

| Sweep | What it was |
|---|---|
| [1](sweep-01.md) | Bug sweep 1 ran on 2026-11-12 and 2026-11-13 against the pre-0.2.1-dev C# codebase, searching across the agent, core, worker, UI, and tests for privacy, data-loss, isolation, reliability, and hardening faults; no standalone sweep report exists, so this page is reconstructed from the commits. |
| [2](sweep-02.md) | Bug sweep 2 ran on 2026-11-15 against BetterRecall 0.2.1-dev (C# agent, core, worker, WinUI 3 UI, CLI, MCP server, and local launcher) across the whole codebase using multiple sweepers and cross-checks (A, B, C, and D slices, with cross-checkers such as A-checks-B, B-checks-C, B-checks-D, and C-chec |
| [3](sweep-03.md) | Bug sweep 3 ran on 2026-11-16 against BetterRecall 0.2.2-dev (C# agent, core, worker, WinUI 3 UI, CLI, MCP server, and local launcher), using multi-area code sweepers, cross-checks, review passes, and a Windows Sandbox verification run; no standalone sweep report exists, so this page is reconstructe |
| [4](sweep-04.md) | Bug sweep 4 ran on 2026-11-16 and 2026-11-17 against BetterRecall 0.2.3-dev (C# agent, core, worker, WinUI 3 UI, CLI, MCP server, and local launcher), focusing on seams where two or more components meet, using code sweepers, cross-checks, a Windows Sandbox tester, and a host retest; no standalone sw |
| [5](sweep-05.md) | Bug sweep 5 ran on 2026-11-18 and 2026-11-19 against BetterRecall 0.2.3-dev (C# agent, core, worker, WinUI 3 UI, MCP relay, and local launcher) across privacy, worker scheduling, control plane, and launcher/upgrade seams; no standalone sweep report exists, so this page is reconstructed from the comm |
| [6](sweep-06.md) | Bug sweep 6 ran on 2026-11-22 and 2026-11-23 against BetterRecall 0.3.0-dev right after the Rust port (`br-worker`, `br-agent`, `br-core`, `br-cli`, `br-mcp`, `br-installer`, `br-fetch`, `br-integrity`, and `br-sign`, with the UI still on WinUI 3), combining four phases: a recheck of 300 past fixes  |
| [7](sweep-07.md) | Bug sweep 7 ran on 2026-11-24 and 2026-11-25 against BetterRecall 0.3.0-dev (at commit `e9a1a18a`, right after bug sweep 6), searching across module seams (updater, installer, agent, core, worker, MCP, and C# contracts) using six code sweepers, three cross-checks, and live Windows Sandbox reproducti |
| [8](sweep-08.md) | Bug sweep 8 ran on 2026-11-28 and 2026-11-29 against BetterRecall 0.4.0-dev (planned as Checkpoint 6 in v0.4-plan.md, after two unnumbered limited diff sweeps at checkpoints 3 and 5), using eight read-only module sweepers (`S1` to `S8`, one module or crate group each: `br-agent`, `br-core`, `br-work |
| [9](sweep-09.md) | Bug sweep 9 ran on 2026-11-29 against BetterRecall 0.4.1-dev (planned as Checkpoint 7 in v0.4-plan.md, the first full seam sweep after replacing WinUI 3 with the GPUI `br-ui` app), searching interactions across modules (data pipeline, control plane and lifecycle, install/models/update/integrity, UI  |
| [10](sweep-10.md) | Bug sweep 10 ran on 2026-11-30 and 2026-12-01 against BetterRecall 0.4.3 (`v043`, starting at commit `23b6c48`), covering the new 0.4.2 and 0.4.3 features (Lite edition, MCP tools and approvals, OS Integrity, key trust, release signing, and updater/fetch) using six read-only code sweepers, a merged  |
| [11](sweep-11.md) | Bug sweep 11 ran on 2026-12-01 against BetterRecall 0.4.3 (`v043`, after sweep 10, per-model Uninstall, and the new `motion.rs` animations landed), exercising the UI, installer, MCP prompts, and full Rust test suite inside Windows Sandbox across four parts: Part A UI/UX sandbox inspection (`U1` to ` |
| [12](sweep-12.md) | Bug sweep 12 ran on 2026-12-01 and 2026-12-02 against BetterRecall 0.4.3 (`v043`, covering 0.4.3-Prerelease and the 0.4.3-beta release candidate), combining three stages: a full code sweep by six Claude sweepers (`Ac` to `Fc`) and two Gemini sweepers (`C1` to `C3` and `D1` to `D16`, checked and renu |
| [13](sweep-13.md) | Bug sweep 13 ran on 2026-12-02 against BetterRecall 0.4.4-beta (branch `v044`, code at `40f4f8ad`) as a cross-crate seam audit by five Claude read-only sweepers covering agent-worker, UI-agent pipe, capture to search and replay, installer/updater/models, and MCP/CLI-agent, followed by a Windows Sand |
| [14](sweep-14.md) | Bug sweep 14 ran on 2026-12-05 against BetterRecall 0.4.5-beta.part3 (branch `v045`) across the UI (`A` slice), agent (`B` slice), and worker/models (`C` slice) after the 0.4.5 part 2 and part 3 changes. |
| [15](sweep-15.md) | Bug sweep 15 ran on 2026-12-09 against the 0.4.6 feature work (branch `v046`, which later shipped as BetterRecall 0.5.0-beta) across four slices: worker and contracts (`A`), agent capture/audio/pipeline (`B`), bench/models/core (`C`), and UI (`D`). |
| [16](sweep-16.md) | Bug sweep 16 ran on 2026-12-09 against BetterRecall 0.5.0-beta (branch `v046`, after Part A and Part B AMD Experimental landed) as a full-codebase trace by six Gemini 4 Neon Medium agents across slices A through F (agent capture/replay, agent host/models/reindex, core/chat/store, worker/contracts, U |
| [17](sweep-17.md) | Bug sweep 17 ran on 2026-12-12 against BetterRecall 0.5.3-beta (branch `v053`, from `v052`) as a read-only code sweep in six slices (agent capture/audio, agent host/worker/scheduling, worker, core, UI, and contracts/installer/MCP/OS Integrity) that checked past fixes for regressions and searched for |
| [18](sweep-18.md) | Bug sweep 18 ran on 2026-12-19 against BetterRecall 0.6.0-beta (branch `v060`, after Recall Gate landed) as a read-only full-codebase sweep in slices covering every crate, checking past fixes for regressions and searching for new bugs, with each finding verified against the code before fixing. |
| [19](sweep-19.md) | A UI and edge-case sweep on 2026-12-19 against BetterRecall 0.6.0-beta (branch `v060` at `ce0d0ead`). A code judge triaged it, and it was tested in Windows Sandbox and on a slow test PC (i5-7500). |
| [20](sweep-20.md) | A limited read-only code sweep on 2026-12-21 against BetterRecall 0.7.0-beta before its release (branch `v070` at `7d3f616`, covering the 124 files and +26.9k lines changed since 0.6.1-beta). Four Claude sweepers read the Recall Gate runtime (`A`), core IPC/MCP (`B`), UI (`C`), and installer/notifications/capture (`D`). |
| [21](sweep-21.md) | Bug sweep 21 ran on 2026-12-22 in two parts against unreleased BetterRecall 0.7.0-beta (branch `v070` at `d7fcd03b`) and the release pipeline (`ci/pipeline` at `4f7b13a7`): Part 1 was a read-only full-codebase bug sweep by eight Opus 5.6 sweepers and four verifiers; Part 2 ("21b") was a read-only pa |
| [22](sweep-22.md) | Bug sweep 22 ran on 2026-12-23 against the whole codebase (checked across unreleased branches `v080`, `v071`, and `v070`) by nine read-only agents covering areas A through I (capture/replay/audio, agent host/updater, store/search/keys, Recall Gate, pipes/MCP/AI/CLI, worker/fetch, UI part 1, UI part  |
| [23](sweep-23.md) | Bug sweep 23 ran on 2026-12-23 against the unreleased 0.8.0 development branch (`v080` at `54dd7ee1`, comparing `git diff v071..v080` after the 0.8.0 optimizations, deduplication merges, and the sweep 22 merges from `v071`), using six read-only agents covering Store (plus merge audit), Worker, Agent |
| [24](sweep-24.md) | Limited sweep on 2026-12-27 of the commits to 0.8.0 since sweep 23 and their links to other parts (`v080` at `06745926`), by four Claude and two Gemini reviewers. 29 findings: 11 medium, 18 low; all fixed. |
| [25](sweep-25.md) | Sweep on 2026-12-28 of the commits to 0.8.0 since sweep 24, the structure of the code, the tests and the docs (`v080` at `7a597ef8`). 11 faults in new code (2 high, 5 medium, 4 low), all fixed; the 7 longest files split; 4 missing tests added; 20 statements in docs corrected. |
| [26](sweep-26.md) | Full code sweep on 2027-01-02 of 0.8.0 (`v080` at `a12a6a43`). 66 findings (1 high, 25 medium, 40 low), all fixed; 6 faults in the fixes found by a review and fixed too. |

## Old numbers

On 2026-12-27 the sweeps after 18 were numbered again, because two sweeps had the number 19. Code, tests, commits and finding IDs such as `s20 E15` keep the old numbers.

| Sweep | Date | Old number |
|---|---|---|
| 19 | 2026-12-19, 0.6.0-beta | 19 (IDs `S19-A` to `S19-C`, `S19-T`) |
| 20 | 2026-12-21, 0.7.0-beta | 19 (IDs `A1` to `D5`) |
| 21 | 2026-12-22, 0.7.0-beta | 20 |
| 22 | 2026-12-23, all versions | 21 |
| 23 | 2026-12-23, 0.8.0 | 22 |

## Single bugs

| Report | What it was |
|---|---|
| [Other programs freeze](freeze-ui-automation.md) | The search for password fields read every row of long lists and froze the program in front (2027-01-03, performance-critical). Process Lasso confirmed, Brave as an edge case, Task Manager ruled out for now |
