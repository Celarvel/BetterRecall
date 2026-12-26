# Privacy and security review

BetterRecall stores what a person sees and hears, so every change that touches this data gets a separate review. This page lists the rules and the questions of that review.

To report a vulnerability, use the private way in [SECURITY.md](../../SECURITY.md), not a public issue.

## When it is needed

A change to capture, exclusions, redaction, replay, the store, keys, the lock, deleting, export, backup, the pipes, MCP, the localhost interface, Recall Gate, AI features, updates, Setup or the logs. If in doubt: yes.

## Fail closed

If a protection can't do its work, the data is not saved, not shown and not sent.

- Text recognition is missing: the screen is not saved, because passwords and card numbers in it could not be hidden. From 0.7.0; in 0.8.0 there is a setting for it, on by default.
- A part of a replay was not checked: it is black.
- Settings can't be read: the strict values apply.
- A signature or a hash is wrong: stop. Never "warn and go on".

If the program continues with less protection in some case, that is a decision of the maintainer. It is written in the plan, and the user is told on screen.

## What must never leave

| Place | Never in it |
|---|---|
| Logs, crash lines, error texts | Captured text, search words, window titles, passwords, keys, tokens, account names from paths |
| Replays, thumbnails, exports | Excluded apps and windows, unread screens, text that a redaction should hide. Think of moving windows and the previews of Alt+Tab too |
| Network | Anything captured, unless the user turned on that feature and sees what is sent. Nothing new goes online without a setting that is off by default |
| Other programs (pipes, MCP, localhost) | Data while locked. Data for a program that was not allowed |
| Memory and temporary files | Keys and private text longer than needed. Clear buffers, delete temporary files after a crash too |
| Repository, issues, test files | Real captures, real names, real keys. Tests use made-up data |

## Settings that weaken protection

Settings in `rust/crates/br-contracts/src/privacy_guard.rs` are guarded. Making one weaker needs the user's confirmation, and it takes the same way for the window, the command line, MCP and imports. A change made behind the program's back is undone. A new setting that can weaken protection belongs in this list.

## Questions for the reviewer

1. What does the change claim? Is it true in the code?
2. Which private data can reach this code, and where does it go next, including error paths?
3. What happens if a check fails, is slow, is missing or crashes halfway?
4. What happens while locked, paused, during sleep, after a restart, and with a second user or a remote session?
5. Is deleted data gone everywhere: store, index, pictures, replay buffer, caches, backups that are still being made?
6. Can another program of the same user call this, change its files or answer in its place?
7. Is text from outside (a window title, a web page, an AI answer, a file) ever used as code, a path or an address?
8. Are keys and signatures checked before the data is used, not after?
9. Do Full and Lite both keep the promise?
10. Do the texts on screen say what really happens?

## How it is done

- The reviewer did not write the change. Give them the change and its goal, not your own opinion that it is fine.
- They try to break it. Each finding has a concrete case: what an attacker or a chance event does, and what comes out.
- High and medium findings are fixed before the change is merged, and the fix is reviewed again.
- After a fix, look for the same mistake in the other places that handle the same data.
- When the behaviour is verified, add a test ([tests.md](tests.md)) and a hand check with priority High ([hand-checks.md](hand-checks.md)).

## Marks in the code

Three kinds of comments show places that a later change must not break: `// SAFETY:` at every `unsafe` block, `// PRIVACY:` where data is hidden or refused, `// LOCK:` where the order of locks matters. Read them before you change the code around them ([code-style.md](code-style.md)).

## Writing about faults

This repository is public. A fault that is not yet fixed in a version people use is named in general words in the docs and commits, without the steps to use it. Details go into a private advisory until the fix is out.
