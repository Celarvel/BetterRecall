# Keeping the docs up to date

Which document changes with which kind of change, and where a plan goes when its version is done. Docs change together with the code, not later.

## Where things are

| Folder or file | What is in it |
|---|---|
| `docs/README.md` | Where every document is |
| [docs/system](../system/) | How every part works today |
| [docs/userguide](../userguide/) | The user guide, one page per topic |
| `docs/user-guide.md` | The older guide on one page. Released versions link to it, so it stays |
| [docs/procedures](./) | How work is done |
| [docs/AIguide](../AIguide/) | Rules for AI agents |
| [docs/Models](../Models/SUMMARY.md) | The AI models: versions, training, test results, limits |
| [docs/versions/plan](../versions/plan/) | Plans and designs; `research/` has measurements and studies |
| [docs/versions/archive](../versions/archive/) | Features and changes of each version |
| [docs/bugsweep](../bugsweep/) | One report per bug sweep, and one per single bug that needs its own |
| [docs/releases](../releases/) | Release notes and changelogs. Release scripts read this folder |
| [docs/system/recall-gate](../system/recall-gate/) | Help that is built into the program |

Each folder has a `SUMMARY.md` that lists its files.

## What to update

| Change | Documents |
|---|---|
| New, changed or removed feature | `docs/system`, the user guide page, the changelog of the version, the plan |
| New setting, or another default or limit | `docs/system`, the user guide page that explains it |
| Command line, MCP tool or pipe command | `docs/system`, the user guide page |
| Recall Gate blocks or script functions | `docs/system/recall-gate`. `code.md` is for people, `code.mcp.md` is the short form for AI; change both |
| Bug fix | The changelog of the version. `docs/system` if the behaviour changes |
| Text on screen | The user guide, if it names the old text |
| Build, test or release script | `Scripts/Scripts.md`, and the procedure that uses it |
| New way of working | `docs/procedures`, and `docs/AIguide/AGENTS.md` if agents must know it |
| Decision about later work | The plan of that version |
| Measurement or study | `docs/versions/plan/research` |
| System requirements, installation | `README.md` |

A document that was added, renamed or removed: update the `SUMMARY.md` of its folder in the same commit, and search for links to it. Search `rust` and `Scripts` too, because some documents are read by the program ([code-style.md](code-style.md)).

## The life of a plan

1. A plan starts as `docs/versions/plan/v<version>-plan.md`. It says what will be built, why, and what was decided.
2. While the version is built, each item gets its state: built, skipped with the reason, or moved to another version. New decisions are added with their date.
3. When the version is finished, its features and changes are written into `docs/versions/archive`, and how the parts work now into `docs/system`. Release notes and the changelog are in `docs/releases`.
4. The plan stays in `docs/versions/plan` as a record. Mark it as done at the top. It is not updated any more, so it can differ from the program. For the present state, read `docs/system`.
5. Items that were not built move into the plan of a later version, so that nothing is left only in an old plan.

## How to write

- Plain English, short sentences, for a reader who does not know the project. The first sentence says what the page is.
- Facts come from the code. If a document and the code differ, the code is right and the document gets corrected.
- Say what is open, unknown or only in an unreleased version.
- Relative links that work on GitHub.
- Tables for lists of facts, no filler, no praise.
- This repository is public: no private names or addresses, no paths of your own PC, no keys, no real captures, no steps to use a fault that is not fixed yet.

User guide pages have more rules: [wiki-writing.md](wiki-writing.md).
