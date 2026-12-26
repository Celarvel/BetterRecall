# AI guide

This folder has the rules that an AI coding agent should follow when it works on BetterRecall. They are in [AGENTS.md](AGENTS.md). This page explains to people how to use and change that file.

`AGENTS.md` is a public version of the rules that the maintainer uses with AI agents every day. Everything about the maintainer's own PC was taken out, and a guide to this repository was added: what to read first, where things are, commands for build and test, rules for code, tests, texts, privacy and git, and known traps.

You don't need an AI tool to contribute. The same rules, written for people, are in [docs/procedures](../procedures/).

## Use it

Tools look for a file with a certain name in the root of the repository. The repository has none there, so that everybody can choose. Make a small file that points to the rules, and don't commit it.

| Tool | File in the root | Content |
|---|---|---|
| Claude Code | `CLAUDE.md` | `@docs/AIguide/AGENTS.md` |
| Gemini CLI, Antigravity | `GEMINI.md` | `@docs/AIguide/AGENTS.md`, or a copy of the text |
| Tools that read `AGENTS.md` | `AGENTS.md` | A copy of the file |
| Any other tool | | Start with: "Read docs/AIguide/AGENTS.md and follow it." |

A line with `@` and a path imports the file, so you always have the newest rules. If your tool does not know such lines, copy the text, and copy it again when the file changes.

To check that it works, ask the agent: "When may you change a failing test in this project?" It should name three cases.

## Change it for yourself

| Part | Keep it? |
|---|---|
| Start, Repo map, Build + test, Settings, UI text, Traps | About this project. Keep. For another project, write your own. |
| Tests, Code, Privacy + security, Git | Rules of this project. Pull requests are reviewed by them. |
| Output, Before irreversible | General habits. Change them as you like. |

Useful things to add in your own root file, below the import line:

- where temporary files and builds go on your PC, and which drives have room
- how many processor cores a build may use
- folders and programs that the agent must not touch
- which steps it may do without asking
- which test PCs or virtual machines it may use
- the language it should answer in

Keep that file private. It describes your PC, and this repository is public.

A rule in a file is a request, not a lock. Use the permission settings of your tool to block what must never happen, such as pushing or opening key files. Read the changes before you commit them.

## Why it is written so short

The agent reads the whole file at the start of every session, and every word costs time and money. Short fragments keep all facts in less text. The section "Output" also asks the agent to answer in that style.

If you want normal sentences, write this below the import line:

```
Answer in normal, complete sentences. This replaces the first rule of the section "Output".
```

Texts for users, such as buttons, release notes and docs, are always written in plain English. The short style is not used there.

## When to update it

Update `AGENTS.md` in the same pull request when:

- a command, a script, a folder or a crate named there changes
- a rule in [docs/procedures](../procedures/) changes; both must say the same
- a version is released or frozen, because the section "Git" names the branches
- agents make the same mistake twice; add one line to "Traps"

Take out what is no longer true. Keep the file under about 10 KB. Check that every command still works before you write it down.
