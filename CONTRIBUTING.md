# Contributing to BetterRecall

Thanks for helping. BetterRecall is published by its contributors under AGPL-3.0-only (`LICENSING.md`); contributions are accepted under the same licence.

These rules apply to every contribution, however it was made. If you use AI tools, read [Using AI tools](#using-ai-tools) as well.

## Privacy comes first

BetterRecall records what people see and hear on their PC. Privacy is the core of the project and not negotiable.

- Captured data never leaves the PC. New network use needs a setting that is off by default.
- Never weaken encryption, locking or the filters. When a check fails, the screen stays hidden.
- Point out every change that touches privacy or security in the description, even a small one.
- Never post captured text, screenshots of your history, keys or passwords. Read logs and remove private details before you share them.
- Report security problems in a private advisory (`SECURITY.md`), never in a public issue or pull request.

## Your responsibility

- You are responsible for what you submit. Read every changed line before you ask for a review.
- Understand the change: be able to say what it does, why it is right and what it could break.
- Submit only what you may publish under AGPL-3.0-only.
- Be honest about what you checked. If something is not tested or you are unsure about it, say so.

## Issues

- Bugs and feature ideas: use the issue forms. Search first; add to an existing issue rather than opening a duplicate.
- A bug report needs real steps, versions and log lines from a PC where the bug happened.
- Discuss large changes in an issue before you write the code.

## Code

1. Build and test as the README describes: `python Scripts/dev_build.py --test`, then `cargo clippy --workspace --all-targets -- -D warnings` in `rust\`.
2. Every source file starts with `SPDX-License-Identifier: AGPL-3.0-only` and `Copyright (c) Celarvel`.
3. One topic per pull request. No unrelated clean-up, renaming or reformatting, and no new dependency without a reason in the description.
4. Commit messages: a short summary line (`area: what changed`), then why.

## Tests

- Leave new tests out of the pull request. They are added after the change is reviewed and shown to fix the issue ([tests.md](docs/procedures/tests.md)).
- The existing tests must pass. Do not change, skip or delete one to make it pass. If a test looks wrong, or your change alters what it checks on purpose, say so in the pull request.
- Tests never reach a real network endpoint.
- Describe what you tested by hand, and on which Windows version and hardware.

## Pull request description

Write a clear changelog in plain language:

- what was wrong or missing,
- what changed,
- what a user will notice,
- how you checked it.

A list of changed files is not a changelog.

## Using AI tools

You may use AI tools for code, docs, translations, issues and pull requests. All rules above apply, and the review is the same.

- **You stay responsible.** "The AI did it" does not explain a bug, a leak or a licence problem. A person must review the result and understand it before anyone else is asked to.
- **People talk to people.** An AI tool may open and edit issues and pull requests on its own. It must not take over the discussion: answer questions and review comments yourself, in your own words. Using a tool to translate or correct your text is fine.
- **Be open about it.** Name the tool in the issue or pull request and say what it did, for example: "Written with (tool name), reviewed and tested by me on Windows 11 24H2". Spelling help and simple code completion need no mention.
- **Check what it claims.** Tools invent functions, log lines and test results. Confirm that a bug really happens, and never report a test that was not run.
- **Keep private data away from it.** Never give an AI tool captured screens, text, audio, history files, keys or passwords, yours or anyone else's. Use made-up data.
- **Keep security problems away from public places.** Do not let a tool post one in an issue or pull request.
- **Give it the rules.** Point the tool to [AGENTS.md](docs/AIguide/AGENTS.md), which has the rules of this repository.

Issues and pull requests that ignore these rules can be closed without a full review.

## Docs

User-facing changes update `README.md` or the user guide. [docs/README.md](docs/README.md) says where every document is, and [docs-upkeep.md](docs/procedures/docs-upkeep.md) which pages must change with your change.
