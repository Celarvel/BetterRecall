# BetterRecall documentation

Where every document of this project is. Each folder has a `SUMMARY.md` that lists its pages.

| You want to | Go to |
|---|---|
| Use BetterRecall | [User guide of the released version](user-guide.md), or the [pages of the next version](userguide/SUMMARY.md) |
| Know how a part works, or find its code | [system](system/SUMMARY.md), start with the [overview](system/overview.md) |
| Look up a setting key | [system/settings.md](system/settings.md) |
| Know when a feature came and why | [versions/archive](versions/archive/SUMMARY.md) |
| See what is planned, or why something was decided | [versions/plan](versions/plan/SUMMARY.md) |
| Read what a bug sweep found | [bugsweep](bugsweep/SUMMARY.md) |
| Know the models: training, tests, limits | [Models](Models/SUMMARY.md) |
| Contribute, test, release | [procedures](procedures/SUMMARY.md) |
| Work on the code with an AI agent | [AIguide](AIguide/README.md) |

## Fixed places

The program or the release scripts read these files, so they can't move without a change to the code:

| Folder or file | Used by |
|---|---|
| [releases](releases/) | Release notes and changelogs; the installer and the release scripts |
| [recall-gate](recall-gate/) | Help inside the Recall Gate editor. Moves to `system/recall-gate` with 0.8.0 |
| [images](images/) | Pictures of the README |
| [user-guide.md](user-guide.md) | Linked from the released app |

## Which version the pages describe

The released version is 0.6.1. Versions 0.7.0 and 0.7.1 are finished and in their last checks, 0.8.0 is in development. `system` and `userguide` describe 0.8.0 and mark what is newer.

When you change something, [docs-upkeep.md](procedures/docs-upkeep.md) says which pages must change with it.
