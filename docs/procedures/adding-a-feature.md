# Adding or changing a feature

The steps for a new feature, setting, command or window, from the first look at the code to the docs.

## 1. Look for what is already there

BetterRecall has many small parts, and duplicates were a large share of what bug sweep 20 found. Before you add a module, a pipe command, a setting, a background thread or a window:

1. Look up the feature in [docs/system](../system/).
2. Search the code for the words a user would use and for the setting name.
3. If something close exists, extend it. Write a second version only if the first can't do it, and say why in the plan.

## 2. Decide where it goes

- New features go into the version in development only ([branches-and-versions.md](branches-and-versions.md)).
- Write the behaviour down in the plan of that version, in [docs/versions/plan](../versions/plan/), before the code: what it does, what it does not do, the default, and what happens when it fails. For anything bigger than a small change, ask in an issue first.
- Keep the change small. No cleanup of other code on the side.

## 3. Rules for every feature

| Topic | Rule |
|---|---|
| Network | Nothing new goes online without a setting that is off by default. Captured data stays on the PC. |
| Privacy | If a check can't run, the result is "don't save" or "don't show". See [privacy-and-security-review.md](privacy-and-security-review.md). |
| Lite and Full | Say what the feature does in both editions. Lite has no image vectors and fewer models. |
| Lock and pause | Say what happens while BetterRecall is locked, paused, or has capture turned off. |
| Fallbacks | Since 0.7.0: if something fails several times and BetterRecall now runs on a fallback, the user gets one notification, a banner that goes away by itself when the fault is gone, and a log line. No silent fallbacks. |
| Capture | Never capture with Windows' yellow border around the screen. |
| Confirmations | Don't ask twice for the same thing. If a question is needed, the safe answer is the default button. |

## 4. Adding a setting

1. Add the field and its default in `rust/crates/br-contracts/src/settings.rs`.
2. Update `tests/fixtures/contracts/Settings.json`. The tests of `br-contracts` compare the two.
3. Describe it for the Settings pages in `rust/crates/br-ui/src/views/settings_schema.rs`: page, name, description, limits.
4. If a value of it makes protection weaker, add it to `rust/crates/br-contracts/src/privacy_guard.rs`. Weakening then needs a confirmation, whether the change comes from the window, the command line, MCP or an import. Making protection stronger never asks.
5. Choose a default that keeps the behaviour of existing installs, unless the change is meant to reach them. Say in the release notes if it does.
6. Use the setting in one place. The agent, the worker and the window must not each work out the same thing.

## 5. Text, languages, docs

1. Write the English text as in [ui-and-text-style.md](ui-and-text-style.md).
2. Translate it into the 9 other languages ([translations.md](translations.md)).
3. Update the user guide: the page in [docs/userguide](../userguide/) that explains this part ([wiki-writing.md](wiki-writing.md)).
4. Update the other docs that change with it ([docs-upkeep.md](docs-upkeep.md)).

## 6. Check it

1. Run the program and use the feature the way a user would. Use a development build with its own data folder: `python Scripts/dev_build.py --run` starts it with the folder in `BETTERRECALL_DEV_HOME`. The script's default for that folder is a drive that your PC may not have, so set the variable first.
2. Look at every changed window in light and dark theme, narrow and wide, and with the keyboard only.
3. When the behaviour is verified, add a test where one is practical ([tests.md](tests.md)).
4. `python Scripts/run_tests.py -p <crate>` and `cargo clippy --workspace --all-targets -- -D warnings` (in `rust/`) must pass.
5. Add the feature to the next hand-check list ([hand-checks.md](hand-checks.md)).
6. For anything that touches private data, the lock, keys, the network or updates: a review by somebody who did not write it.
