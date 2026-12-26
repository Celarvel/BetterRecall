# Branches and versions

How the branches of BetterRecall are used, what may still change in a finished version, and how a fix gets from one version to the next.

## Branches

| Branch | What is on it |
|---|---|
| `main` | The default branch: the docs, the release workflows and the code that new contributors start from. On 2026-12-26 its version is 0.7.0-beta, a little behind `v070`. |
| `v070`, `v071`, `v080` | One branch for each version that is not released yet. Each one contains the one before it. |
| topic branches | Short-lived, made from the version branch they belong to, and merged back into it. |

A version is released by a tag on its release commit, such as `v0.6.1-beta`. The version branches of released versions were deleted after 0.6.0-beta; the tags stay.

State on 2026-12-26:

| Version | State |
|---|---|
| 0.6.1-beta | Newest release (2026-12-20) |
| 0.7.0, 0.7.1 | Finished, frozen since 2026-12-25, in hand checks, not released |
| 0.8.0 | In development on `v080`, unreleased until at least 2027-01-08 |

Only the maintainer pushes to these branches, tags, and publishes.

## Version numbers

- The only place for the version is `[workspace.package]` in `rust/Cargo.toml`.
- A pre-release part with a number is written with a dot: `hotfix.10`, not `hotfix10`. Without the dot, `hotfix10` would sort below `hotfix9`. `Scripts/build_installer.py` refuses the wrong form.
- Installed copies only move forward. A bad release is replaced by a newer one, never deleted or downgraded.
- After 0.8.0 the feature set is frozen. Later 0.8.x versions are fixes only, and 1.0.0 is made from the last of them ([v1.0.0-plan.md](../versions/plan/v1.0.0-plan.md)).

## Which version gets a change

This rule was made for the findings of bug sweep 20 and has been used since:

| Change | Goes into |
|---|---|
| Data loss, privacy, security, crashes | The version that is being finished |
| Bugs in a feature that is new in that version | The same version |
| Small, rare or old bugs | The next patch version |
| Optimizations and merged duplicates | The next minor version, unless they fix a real bug |
| New features | The version in development |

## Frozen versions

A version is frozen when it is ready for the hand checks. From then on:

- No features, no cleanup, no small fixes.
- A serious fault (medium or high) that the hand checks find may still be fixed. It is reported to the maintainer, and a new hand-check build is made.
- A low fault goes into the version in development.
- Everything else needs the maintainer's word for exactly that change.
- Whatever changed is checked by hand again in the next round ([hand-checks.md](hand-checks.md)).

## Moving a fix forward

A fix is made once, in the oldest unreleased version that has the fault, and then merged forward.

1. Check which versions have the fault. The code may differ between them.
2. Make the fix and its test on the oldest one, for example `v070`.
3. Merge `v070` into `v071`, then `v071` into `v080`. Don't skip a branch and don't copy the change by hand.
4. After each merge, read the conflicts again. The newer version may have rebuilt that code, so the fix can be needed in another place, or not at all.
5. Run the tests of the touched crates on every branch.

Example: the certificate fix of 2026-12-26 is `daa04c06` on `v070`, `c1c3a1f8` (merge) on `v071` and `426d46a5` (merge) on `v080`.

## Commits

- First line: `type(area): what changed`, such as `fix(audio): the capture of the PC's sound loses nothing (D-87)`. Common types are `fix`, `feat`, `docs`, `test`, `perf`, `build`, `ci` and `i18n`.
- Then why, if the first line does not say it. Name the finding or decision number if there is one.
- One item, or a small group of related items, per commit. Stage files by name, not with `git add -A`.
- Work done with an AI tool says so in the last line, such as `Assisted by Claude Code`.
- For several pieces of work at the same time, use one git worktree and one branch each.
