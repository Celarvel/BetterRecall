# Release procedure

How a BetterRecall release is built, checked and published. Only the maintainer signs, tags and publishes; everybody else can use sections 1 to 3 to check a build.

Parts marked "0.8.0" need scripts that are on the branch `v080` and not on `main` yet. On 2026-12-28 the newest release is 0.7.1-beta; 0.8.0 is in development.

Related pages: [release-signing.md](release-signing.md) (Windows signature), [ci-release-pipeline.md](ci-release-pipeline.md) (the build on GitHub), [key-trust.md](../system/key-trust.md) (release keys), [hand-checks.md](hand-checks.md) (the hand test in detail).

## 1. Before the build

1. `main` is green: `python Scripts/dev_build.py --test` and `cargo clippy --workspace --all-targets -- -D warnings` in `rust/`.
2. The version is set in `rust/Cargo.toml` (`[workspace.package]`, the only version source since 0.4.3). Pre-release parts that carry a number are written with a dot (`hotfix.10`, not `hotfix10`, which would sort below `hotfix9`); `build_installer.py` refuses the second form.
3. The docs in [docs/system](../system/) describe the release commit ([docs-upkeep.md](docs-upkeep.md)).
4. Open GitHub issues labelled `release-blocker` are closed.
5. Only when a new search model makes vectors that do not fit the ones of the last release: raise the index version, see below. Never for a release whose vectors still fit.
6. The banner of this version exists, in a dark and a light version: `docs/images/releases/<number>-dark.png` and `<number>-light.png` for GitHub (already on `main`), and the same two names in `rust/crates/br-ui/assets/whats-new/` for the app. The version's line in `BUILT_IN` (`rust/crates/br-ui/src/views/release_notes.rs`) names the banner, not `None`. 0.7.1 went out without one.
7. The version's line in `BUILT_IN` has the release date, not `None`: the planned time in UTC, such as `Some("2026-12-28T03:00:00Z")`. The app cannot get the date later, so a build without it never shows one, as in 0.7.1. If the release moves to another day, change the date and build again.

### Change a model (0.8.0)

Auto hardware compares each model with answers that were stored when the app was built. They belong to one version of the model. Without them the new version stays on the processor.

1. Update the catalog with `Scripts/models/model_catalog.py`.
2. Put all models of the catalog in one folder (`embeddinggemma-2`, `embeddinggemma-2-lite`, `nsfw-filter`, `adult-text`, `ocr`, `ner`).
3. Build a debug worker and run `python Scripts/make_model_checks.py results --worker <br-worker.exe> --home <empty folder> --models <folder>`.
4. `cargo test -p br-worker` fails while a model of the catalog has no stored answer.

### Raise the index version (0.8.0)

The index version is one number. It says which generation of BetterRecall's search model made the vectors of a history, and it only goes up. Embedding 1.0, 1.1 and 1.2, Full and Lite, are version 1.

1. Raise `INDEX_VERSION` in `rust/crates/br-contracts/src/embedding_models.rs` by one. This is the only place where the number is written by hand.
2. Export the search model, Full first, then Lite. `export_embeddinggemma2.py` writes the number into `manifest.json`, `export_lite.py` takes it from there. A staging script that starts from the last manifest keeps the old number, so set `indexVersion` in it.
3. Upload the models and run `python Scripts/models/model_catalog.py <revision>`. It copies the number from the manifests into the catalog.
4. `cargo test -p br-contracts` fails while the app and the catalog have different numbers.

What users see: the first start with the new model reads the whole history again in the background. Until that is done, search by meaning finds only what is already done. BetterRecall 0.8.0 and later with a lower number do not open that history any more, and they refuse its backups. 0.7.x does not check the number: it opens the history and mixes its own vectors into it. Say all of this in the release notes, and that going back to 0.7.x is not supported.

## 2. Build

```powershell
python Scripts/release_keys.py sign [-- build args]
```

Once per worktree, before the first full build: `python Scripts/models/stage_genai_runtime.py`. It fetches the pinned OpenVINO GenAI DLLs (254 MB unless cached) and records their hash; without that record the build stops and names this script.

`release_keys.py` asks for the passphrase in the terminal and runs `build_installer.py --trust --key`. It first runs `br-sign key-check --version <version>`, which refuses an expired trust file and a key whose channels do not cover the version (a dev-only key cannot sign a stable release). `--resign` re-signs an existing layout without building; `build_installer.py --skip-build` refuses a layout whose build stamp names another version. The release private key never leaves the release machine and is never committed. `--sign` adds Authenticode signing once a code-signing certificate exists (1.0.0 and later).

Dev builds are unsigned and need no passphrase: `python Scripts/build_installer.py --dev` writes `BetterRecall-Setup-<version>-dev.exe` to `artifacts/release-dev`. Binaries built with `BR_DEV_BUILD=1` count as having the Developer Mode machine flag, and the agent turns on Developer Mode, sets the log level to Debug and turns off hiding BetterRecall's own windows from capture at every start. `--dev` refuses `--trust`, `--key` and `--sign`, and `release_keys.py sign` refuses `--dev`. Never publish a dev build.

Before signing (from 0.7.0 on), build a hand-check build with `python Scripts/build_installer.py --handcheck` and test it. It is signed with an evaluation key of its own that releases do not trust, never updates itself and is never published. Install the signed release over it afterwards. See [hand-checks.md](hand-checks.md).

Output in `artifacts/release/`: `BetterRecall-Setup-<version>.exe`, its notices file, `update.json` and two signatures of it:

- `update.pq.sig.json`: hybrid signature (ECDSA P-256 + ML-DSA-65). Versions from 0.4.5 on need it.
- `update.sig.json`: P-256 only, for 0.4.4 and older.

An unsigned build without `--dev` has its own folder from 0.7.1 on, `artifacts/release-unsigned/`, so it never replaces the signed Setup. `build_installer.py` refuses an unsigned build into a folder that holds `update*.json`, and it refuses `--payload-version` for a signed build. In 0.7.0 and older, an unsigned build still writes to `artifacts/release/`: build the signed release last.

Which path: hand-test rounds use a build made on the PC. Releases use CI ([ci-release-pipeline.md](ci-release-pipeline.md); first used for 0.7.0-beta): sign on the PC -> SignPath on CI -> sign on the PC, all from one `python Scripts/ci_sign.py release` run (asks the passphrase once, starts and waits for both CI runs, signs both files); approve the `release-signing` review on GitHub when it asks. The files land in `artifacts/release-ci/<version>/` and go through sections 3 to 6 like a PC build. Keep the `symbols/` folder in there for crash reports (`Scripts/symbolize_crash.py`); it is not a release asset. The PC build stays the fallback for a release if CI is down.

## 3. Test

1. Windows Sandbox install test: `python Scripts/sandbox_installer_test.py` (fresh install, upgrade from the previous release, Modify, uninstall with and without data).
2. With `--sign`: `Scripts/sandbox_sign_test.py` in the sandbox. It signs a copy of the unsigned installer with a throwaway certificate and checks the trailer and stub; it does not cover the layout signing of `build_installer.py --sign` or the agent's integrity check on signed binaries, so also run the installer sandbox test on the signed build.
3. Start the installed app in the sandbox, run a search, save a replay, open every settings page.
4. Silent uninstall: do not judge it by the exit code of `QuietUninstallString`. Setup starts from the install folder, restarts itself from the temp folder and returns 0 at once, so Windows and winget always see 0, also when the uninstall fails. The real code is visible only when Setup is started from another folder: `BetterRecall-Setup-<version>.exe /uninstall /S`. `QuietUninstallString` keeps the data; with `/deletedata` added, code 1 also means that data is left. In a test, wait until the install folder is gone and check the folders yourself.

### Hand test on a real PC (required from 0.6.1)

Many 0.6.0-beta bugs and regressions reached users because the release was checked by automated tests and the sandbox only. From 0.6.1 on, no release is published until this has been done:

1. Install the release build on a real PC with the installer (upgrade over the installed version, the way users get it), not from the build folder and not as a `--dev` build.
2. Test every new feature and every fix in the release plan and changelog by hand on the installed app. Follow the steps a user would take, not only the code path the fix touched.
3. Inspect every changed screen visually: light and dark theme, at least one Catppuccin flavor and accent, reduced motion on and off, 100 % and 150 % display scaling, window resized narrow and wide, keyboard-only use.
4. Record the result for each item in the hand-test checklist (below). An item that could not be checked by hand goes into the release notes under "Not checked by hand"; a failed item blocks the release until it is fixed and checked again.
5. The automated suite (`python Scripts/run_tests.py`), the sandbox install test and the checks on the slow test PC (i5-7500) still run; they do not replace this step.

### Hand-test checklist (from 0.7.0)

The hand test is recorded in a local checklist page instead of the release plan.

- **Before release and before each round:** write `HandTestChecklist/<version>/checklist-<round>.json` listing every new feature and every fix to test since the last release (sections of items with `id`, `title`, `steps`, `expect`, `source`, `priority`, `status: null`, `note: ""`). `priority` is High (private text, the lock, a security question or data at risk), Medium (a feature does not do its job) or Low (looks, wording, rare cases); in each section High comes first, then Medium, then Low, and the page sorts by it. Round 2 and later repeat the items that were not "works as intended". Everything that changed because of round n-1 (each fix, each behavior change, and any other code change since that round's build) must be hand tested again in round n, even if its item was "works as intended" before; a release needs a final round with no such change left untested.
- **Run it locally:** `python Scripts/hand_test_checklist.py serve --version <version> [--round <n>]` serves the page on 127.0.0.1 only and opens `hand-testing-checklist-<version>-<round>.html`. The HTML, CSS and JS in `HandTestChecklist/app/` are shared by every version and round; only the JSON changes. Each item gets one of: Tested, works as intended; Tested, need fixing; Deferred; Deferred to next round; Can't test; Changing behavior; AI assisted testing (the test needs a script or system setup, so an agent runs it under supervision). Notes grow with their text and take images (the + button, paste or drop); the All view ends with a large Additional note for bugs and behaviour changes found outside the items. Results, notes and the additional note save into the round JSON as you go; images save into `HandTestChecklist/<version>/images/`.
- **During the rounds:** no new feature can be added. Existing features can be changed (mark them "Changing behavior"); a change goes into the next round's checklist.
- **Release gate:** an item marked "need fixing" blocks the release until a later round marks it works. "Deferred to next round" and "AI assisted testing" items must be settled in a later round. "Can't test" and "Deferred" items go into the release notes under "Not checked by hand".
- **After release:** `python Scripts/hand_test_checklist.py summarize --version <version> --remove-json` writes `HandTestChecklist/<version>/hand-test-summary-<version>.md` with every round and the final state, then deletes the round JSON files and the images folder. The summary counts images but does not include them.
- The round JSON files and images are never committed or pushed (`.gitignore`). The page code and the summary Markdown are committed.

## 4. VirusTotal

Every release is checked before it is published.

Once per PC, store the API key (VirusTotal account > API key). The script asks for it without showing it, checks it with one hash lookup, and stores it with Windows' own protection:

```powershell
python Scripts/virustotal_check.py --store-key
python Scripts/virustotal_check.py --key-status
```

`--forget-key` removes it. `VT_API_KEY` in the environment still works and wins over the saved key. Never commit the key or paste it into a chat.

Then, for each release:

```powershell
python Scripts/virustotal_check.py --installer artifacts\release\BetterRecall-Setup-<version>.exe --layout artifacts\release\layout --json artifacts\release\virustotal.json
```

- The script first looks files up by SHA-256 only. Files VirusTotal has never seen are listed as `unknown`.
- `--upload` sends unknown files for analysis. An upload makes the file public on VirusTotal, so upload only the final build you are about to publish.
- Exit 0: no engine flags anything. Exit 1: detections. Exit 2: files still unknown or pending. Exit 3: the check did not run to the end (bad arguments, no API key, a missing file, a `--layout` that is not a folder or holds no `.exe`/`.dll`, a network or parse error, or the API quota used up); fix the cause and run it again. Only exit 0 allows a release.

Release rule: publish only when no major engine (Microsoft, Kaspersky, BitDefender, ESET, Avast/AVG, Sophos, Symantec, Trend Micro, McAfee, CrowdStrike, SentinelOne, Malwarebytes, Google) flags a file. A detection by another engine is allowed only when it is written down in the release notes and reported to that vendor as a false positive (most vendors have a web form; attach the VirusTotal link). Keep the `--json` output with the release files.

Unsigned builds are flagged more often by heuristic engines; that is one reason for Authenticode signing at 1.0.0.

## 5. Publish

1. Tag `v<version>` on the release commit and push the tag.
2. Create the GitHub release from the tag. Attach the installer, its notices file, `update.json`, `update.pq.sig.json` and `update.sig.json`, and `emergency.json` with its two signatures if the build made them (section 7). Without `update.pq.sig.json`, versions from 0.4.5 on do not see the release. The agent's update check only accepts releases under `https://github.com/Celarvel/BetterRecall/releases/`.
3. Release notes: what changed, known issues, the VirusTotal links, and any documented detections. Since 0.4.3 they live in two files under `docs/releases/`: `v<version>-release-notes.md` (new features and changes, upgrade notes, known issues, downloads and checks) and `CHANGELOG-<version>.md` (every fix and every problem found, by area, with sweep IDs and commits). The GitHub release text is the release notes file without its first heading, because GitHub already shows the title; attach or link the changelog. The notes open with two or three sentences on what is new, never with "is a beta release" or "Install it over ...", under the heading `## Highlights` with the main points in bold, then short lists (New, Changed, Fixed, at most six entries each). Every release has a banner, at the top of the GitHub text: `rust/crates/br-ui/assets/whats-new/` holds the window's pictures and `docs/images/releases/` the GitHub ones, each in a dark and a light version. The GitHub ones must be on `main` before the release text links to them. Longer text goes below them, folded in `<details>`; the "What's new" window stops reading there. The text above the fold is the same on GitHub and in the app: one file, one wording. Its headings carry the emoji that match the window's icons: `## ⭐ Highlights`, `## 💡 New`, `## ⇄ Changed`, `## 🔧 Fixed` and `## ⚠️ Upgrade notes`. The window leaves the emoji out and draws its icons. The headings inside the fold, and the changelog, have no emoji.
4. Before you publish the draft, look at both: the GitHub page shows the banner in light and dark mode, and "What's new" in the signed build shows the banner and the release date.

## 6. After release

- Write the exact time of the release (UTC, from the GitHub page) into `BUILT_IN` in `rust/crates/br-ui/src/views/release_notes.rs`, on every branch that is not released yet. The "What's new" window turns it into the day in the user's time zone. The build itself has the planned time (section 1, step 7).
- Triage new GitHub issues daily for the first week (labels: `bug`, `enhancement`, `question`, `needs-info`, `needs-triage`, `release-blocker`; the issue forms apply `needs-triage`, so the label must exist in the repository; security reports go through private advisories, see `SECURITY.md`).
- If a release is broken, publish a fixed version rather than deleting the release: installed copies only ever move forward.

## 7. Emergency release (from 0.7.1)

An emergency release makes installed copies update at once instead of waiting until the PC is idle. Use it only for a critical fault: a privacy leak, lost data, a security hole, or something as bad. It is a patch that holds critical fixes and nothing else. No feature goes in, and no fix for anything else.

**First choose the route:**

| The fault | Route |
|---|---|
| Critical, but no security hole: a privacy leak inside the program, lost data, or something as bad | **Open.** Push the fix, build on CI and describe it as for any release. Steps 1 to 4 below. |
| A security hole: malware or another person can get in, even while BetterRecall is locked | **Quiet.** Nothing about it goes to GitHub before the update is out, and for at least 2 days after. See "Security holes: the quiet route" below. |

If you are not sure, take the quiet route. A push can't be taken back.

1. Take the last published version, add only the critical fixes, and raise only the last number (0.8.0 to 0.8.1).
2. Write `docs/releases/CHANGELOG-<version>.md`. It holds only this: one title (`# ...`), one paragraph of intro, the heading `## Critical fixes` with one bullet for each fix (`- **privacy** ...`, `- **data-loss** ...`, `- **security** ...` or `- **other-critical** ...`), and, if you want, the heading `## Checked` with one paragraph. Indent a second line of a bullet by two spaces. Other headings, lists, tables and paragraphs are refused.
3. Start the release with the class and a reason in one plain English sentence of at most 120 characters. An emoji counts as two or more. Web addresses and invisible characters are refused. Users see the reason in the notification.

```powershell
python Scripts/ci_sign.py release --emergency --emergency-class privacy --emergency-reason "Screens of hidden programs were saved"
```

The script refuses a missing class or reason, a new major or minor number, a version that does not raise the last number (0.8.0-beta to 0.8.0), and a changelog with anything but critical fixes. `release-pack` then writes `emergency.json`, `ci_sign.py` compares it with your options and signs it with the release key in the same step as `update.json`. The approval and the one passphrase stay as they are.

4. Attach `emergency.json`, `emergency.pq.sig.json` and `emergency.sig.json` to the GitHub release together with the other files, before you publish it.

An emergency mark can't be taken back quickly. A copy that has read it keeps it until BetterRecall restarts, also if you delete `emergency.json` or the signatures from the release, and most copies install at once anyway. Deleting the files only helps PCs that have not checked yet. If a marked release is bad, publish a newer one with the repair, marked again if it has to arrive at once.

Later releases with the same major and minor number carry the mark on by themselves: `emergencySince` keeps the version of the last emergency patch, so a PC that missed 0.8.1 still updates at once to 0.8.2, and a PC that has 0.8.1 updates to 0.8.2 as usual. The build adds these files without the option; attach them. A new minor version starts without a mark.

Before a mark is carried on, the scripts download it with its `update.json` and check both signatures against the pinned trust files (`ci/trust-pins.json`). A published mark that is not signed with the release key, or belongs to another `update.json`, stops the release: somebody changed that GitHub release, so look at it first. `ci_sign.py` also shows the class and the reason and asks you to type the version since which the mark counts. Without a terminal it stops. The scripts read the list of releases from GitHub; set `GH_TOKEN` if GitHub says that the limit for requests is used up.

### Security holes: the quiet route

A public fix shows attackers the hole before users have the update. So the code stays on the maintainer's PC until most copies have updated.

1. **Keep it local.** Fix it on a local branch that is never pushed. No push to GitHub at all: no branch, no tag, no pull request, no draft, no fork, and no CI run, because CI builds only what is on GitHub. No issue, no commit text and no message on the website about it. AI agents get this rule in their task, and don't push anything from that worktree.
2. **Build and sign on the PC** with `Scripts/ci_local.py` (simulated CI), after the fix is committed on the local branch:

   - `python Scripts/ci_local.py build` copies the commit into a folder without any link to GitHub and runs the steps of `release-build.yml` there: texts, user guide, clippy, all tests, release layout and conformance tests. It refuses a commit that is already on GitHub, and a changelog with more than critical fixes. If a step fails for a reason outside the code, `build --run <folder>` goes on from that step. A new run needs about 25 GB; choose the drive with `--work`.
   - Send `signpath\layout.zip` from the run folder to SignPath. Then run `python Scripts/ci_local.py sign --run <folder> --signed-layout <zip>`. The script shows the texts that will be public, asks for a yes and for the passphrase, signs and packs. It stops with the installer, which goes to SignPath too, and goes on when the same command gets `--signed-installer <file>`. A file from SignPath that differs in more than its signature is refused.
   - Without SignPath use `sign --run <folder> --no-authenticode`, and say so in the release text.
   - The files to publish are in the `release` folder of the run. The mark `emergency.json` is always part of them, with the class `security`.
3. **Say nothing in the public texts.** The class is `security`. The reason, the changelog and the release text say only that a critical security problem is fixed, for example "Fixes a critical security problem". No part of the program, no way in, no name of a file or function. Users see the reason in the notification, and `emergency.json` is public.
4. **Test it as in section 3,** with the hole itself tried before and after the fix. Upload to VirusTotal only when the release is published: files sent there can be read by others.
5. **Publish** the installer and the signed files, without debug files. The tag points to the last public commit, and the release text says that the source code follows.
6. **Wait at least 2 days** after publishing. Wait longer if many copies have not updated yet.
7. **Then publish everything together:** push the code and the tag of the real commit, the full changelog, and a security advisory with what went wrong, which versions have it, what an attacker could do, and who reported it.

The wait gives users time to update. It does not hide the hole: somebody can compare the old and the new installer.

**Still open, before the first quiet release:**

- SignPath's program for open source checks that a build comes from the public repository. Ask SignPath how a security fix can be signed before its code is public. Without an answer, this route has no Authenticode signature.

### What an installed copy does with the mark

- It checks GitHub every 4 hours, so a PC that is on and online sees the mark 4 hours and 15 minutes after publishing at the latest, or 10 minutes after BetterRecall starts if the last check is older than 4 hours.
- It installs at once, also on a metered connection and with notifications muted. It waits only while a save, export, backup, restore, delete or model download runs.
- It shows the reason before and after. If the install fails it tries again after 1 hour, then 2, 4 and up to 24 hours, and the banner in the window says why. A Setup that ends without a result, for example after a power cut, counts as failed too. After 3 failures one notification tells the user to install the version by hand, and from then on it waits until the PC is idle, like a normal update.
- With "Install updates automatically" off, it is a normal update.
- 0.7.0 and older do not know the file. A mark that is missing, damaged or not signed with a valid key leaves a normal update.
