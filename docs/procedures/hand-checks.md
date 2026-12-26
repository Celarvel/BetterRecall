# Hand checks

Before a release, a person tests the installed program by hand. This page describes the list, the page where the results are recorded, and the rounds.

The rule exists since 0.6.1: several faults of 0.6.0-beta reached users because the release had been checked only by automated tests and in Windows Sandbox.

## 1. Make the list

Write `HandTestChecklist/<version>/checklist-<round>.json`. It lists every new feature and every fix since the last release, in sections of items.

| Field | Content |
|---|---|
| `id` | Short and unique |
| `title` | What is tested |
| `steps` | What to do, step by step, as a user would |
| `expect` | What should happen |
| `source` | Plan section, finding or commit |
| `priority` | `High`, `Medium` or `Low` |
| `status` | `null` |
| `note` | `""` |

Priorities: High is private text, the lock, a security question or data at risk. Medium is a feature that does not do its job. Low is looks, wording and rare cases. In each section High comes first.

If an item needs a script, a changed system setting or special hardware, say so in the steps.

## 2. Make the build

Test the program the way users get it: installed with Setup, over the version that is installed now. Not from the build folder and not a development build, because a development build behaves differently.

From 0.7.1 on there is a build type for this: `python Scripts/build_installer.py --handcheck` (on the branches `v071` and `v080`, not on `main` yet). It writes to `artifacts/handcheck`.

- It behaves like the release: same features, defaults, version number and integrity checks.
- Its signer is shown as "Claude - Evaluation Build Only" in About, in Setup, in `betterrecall --version` and in the list of installed apps of Windows.
- It is signed with an evaluation key of its own. `Scripts/handcheck_keys.py create` makes the key once per PC. Releases don't know this key, so they refuse everything signed with it.
- It never updates itself. The release is installed over it afterwards; data and settings stay.
- It is never published.

For 0.7.0 the release build itself is used.

## 3. Run a round

```powershell
python Scripts/hand_test_checklist.py serve --version <version> --round <n>
```

The page opens in the browser and can be reached only from this PC. Results, notes and pictures are saved as you go.

| Result | Meaning |
|---|---|
| Tested, works as intended | Done |
| Tested, need fixing | Blocks the release until a later round marks it as working |
| Deferred to next round | Must be settled in a later round |
| Deferred | Goes into the release notes under "Not checked by hand" |
| Can't test | Goes into the release notes under "Not checked by hand" |
| Changing behavior | It works, but it should work differently |
| AI assisted testing | Needs a script or a system setup; an AI agent runs it under supervision. Must be settled in a later round |

Also look at every changed window: light and dark theme, one Catppuccin flavor with an accent, reduced motion on and off, 100 % and 150 % scaling, narrow and wide, keyboard only.

What you notice outside the items goes into the additional note at the end of the page.

## 4. Between the rounds

- No new features. Existing ones may be changed.
- The next list repeats every item that was not "works as intended".
- **Repeat rule:** everything that changed since the build of the last round is tested again, even if its item worked before. That includes each fix, each changed behaviour and every other code change.
- The release needs a last round after which nothing was changed.

## 5. Finish

After the release:

```powershell
python Scripts/hand_test_checklist.py summarize --version <version> --remove-json
```

It writes `HandTestChecklist/<version>/hand-test-summary-<version>.md` and deletes the lists and pictures. The summary is committed. The lists and pictures never are, because screenshots can show private things.

The other checks before a release are in [release-procedure.md](release-procedure.md).
