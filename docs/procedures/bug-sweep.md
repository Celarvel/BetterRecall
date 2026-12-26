# Bug sweep

A bug sweep is a planned search for faults in a part of the program or in all of it, by several readers at once. This page describes how the sweeps are done; the results are in [docs/bugsweep](../bugsweep/).

## 1. Set the scope

- Choose what is swept: everything since a release (sweep 19), the whole program (sweeps 20 and 21), or only the changes of one version (sweep 22).
- Work on one fixed commit and write it down. Fixes made during the sweep don't change what is read.
- List what is already known: open items in the plans and findings of earlier sweeps. They are not reported again.

## 2. Divide the work

One finder per area, each with a clear border. The areas of sweep 21:

- capture, exclusions, masks, replay
- agent: start, lock, power, tray, updates, notifications
- store, search, deleting, settings, keys
- Recall Gate, integrations, scripts
- pipes, MCP, command line, AI features
- worker: models, devices, downloads
- the main pages of the window
- Settings, first start, languages
- Setup, uninstall, signing, build scripts

Reading each module alone is not enough. Many faults sit where two parts meet: window and agent, agent and worker, capture and search, lock and everything else. Each finder also follows the calls out of the area. When a version is swept, look for faults between two changes that were made separately.

Finders only read. Small temporary tests are fine in a separate copy of the repository.

## 3. Report a finding

A finding needs a concrete case: this input or state gives this wrong result. Leave out style and guesses.

| Field | Content |
|---|---|
| ID | Area letter and number |
| Severity | High: data loss, privacy, security, a crash in normal use. Medium: a function is broken or misleading in plausible use. Low: rare or cosmetic. |
| Versions | Every unreleased version that has it, each one checked |
| Place | File and function |
| Case | What happens, step by step |
| Fix | A proposal |
| Reproduced | Yes, no, and how |

Always check both editions (Full and Lite), and capture that is off, paused or locked. Optimizations and duplicates go into lists of their own, with how to measure them.

At the end, each finder says what was covered and what was not.

## 4. Try to refute every finding

A second person or agent reads each finding and tries to show that it is wrong. Only confirmed findings are fixed. The best confirmation is to see the fault happen: with a small test, or with the real programs in Windows Sandbox. If a finding is confirmed only by reading the code, say so.

## 5. Triage

Sort every confirmed finding before the first fix:

| Finding | Goes into |
|---|---|
| Data loss, privacy, security, crash | The version that is being finished |
| Bug in a feature that is new in that version | The same version |
| Small, rare or old bug | The next patch version |
| Optimization, duplicate | The next minor version |

Findings for a later version go into the plan of that version. Findings that need a decision about how the program should behave go to the maintainer as a question.

## 6. Fix

- The smallest correct fix, made in the oldest version that has the fault ([branches-and-versions.md](branches-and-versions.md)).
- Look for the same mistake in other places.
- Check the fix, then add a regression test with its `why!` line ([tests.md](tests.md)).
- One commit per finding or small group, with the ID in the message.

## 7. Review the fixes

Somebody who did not write the fix reviews it: does it do what it claims, what else could it change, is the privacy check still first, what happens when it is interrupted or run twice? Faults found in the review are fixed and reviewed again. Then run the full tests and clippy.

## 8. Write the report

One file per sweep in `docs/bugsweep`: date, commit, scope, areas, counts by severity, every confirmed finding with its state (fixed with commit, moved to a version, not a bug), what was not covered. Leave out private paths, names and real captured data. A security fault that is not fixed in an existing version is described without the steps to use it.

Everything that changed goes into the next hand-check round ([hand-checks.md](hand-checks.md)).
