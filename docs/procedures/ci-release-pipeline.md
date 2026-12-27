# CI release pipeline (GitHub Actions)

How a release is built on GitHub Actions while the release key stays with the maintainer. Written 2026-12-21, merged into `main` on 2026-12-24. First real run: 0.7.0-beta on 2026-12-27, without SignPath. Before that it ran only as a dry run with throwaway test keys (report: [ci-dry-run-report.md](../versions/plan/research/ci-dry-run-report.md)); no release has been made with it. SignPath is not connected yet. What the maintainer has to set up is in section 8.

Words used here: "PC" is the maintainer's release PC, "run A" is the workflow `release-build`, "run B" is `release-pack`, the "vault" is the maintainer's folder of encrypted release keys. Parts marked 0.8.0 are on the branch `v080` only.

## 1. Goals and rules

- The build that ships comes from GitHub Actions, from the public repository, on GitHub-hosted Windows runners. That is what SignPath Foundation needs to sign it (origin verification: every job before a signing request runs on a GitHub-hosted runner, and the file to sign is a workflow artifact).
- CI runs only for releases, started by the maintainer (`ci_sign.py release`). No schedule, no build on every push, no pull-request trigger. Hand-test rounds stay local: one signed build on the PC (`release_keys.py sign`), no CI. A release is: CI builds (SignPath signs the layout binaries) -> PC signs `integrity.json` -> CI packs (SignPath signs the installer) -> PC signs `update.json`, all in one `ci_sign.py release` run.
- Two signatures stay with the maintainer:
  - **Release key** (ECDSA P-256 + ML-DSA-65, [key-trust.md](../system/key-trust.md)): signs `integrity.json` and `update.json`. It never goes to CI, not even encrypted. The maintainer signs on the PC and CI only receives the signature files, which are public data.
  - **Approval**: run A's `seal` job (the first SignPath request of a release) runs in the GitHub environment `release-signing` with the maintainer as required reviewer. Run B's `pack` job runs in `release-pack` without a reviewer: its gate is the release-key signature on `integrity.json`, verified against the pinned trust chain before anything is packed, and `release-pack` only allows the branch `main`. Run B is started on `main` with the signature branch as input, so its checks are the reviewed ones and a pushed branch cannot change them.
- **One passphrase prompt per release**: `python Scripts/ci_sign.py release` asks once, starts run A, waits, signs `integrity.json`, pushes, waits for run B, signs `update.json`. The passphrase stays in that process's memory and nowhere else. The only other manual steps are the one GitHub approval and SignPath Foundation's own per-release approval in their portal.
- **Authenticode** comes from SignPath Foundation, called from CI. Until SignPath approves the project, those steps are skipped and say so.
- The PC build paths stay as they are: `python Scripts/release_keys.py sign` (release signed on the PC) and `python Scripts/build_installer.py --dev` / `dev_build.py` (dev testing). The CI path is added next to them, not instead of them.
- GitHub Actions safety: third-party actions pinned to a full commit hash; `permissions: {}` at the top of every workflow and the least each job needs; no `pull_request_target`, no workflow that a fork can trigger gets a secret; SignPath secrets are environment secrets of `release-signing` (needs the approval) and `release-pack` (no approval, `main` only), never repository secrets, so a workflow on a pushed branch never sees them.
- Agents never push to `main`, never tag, never publish a release. Publishing stays manual on the PC ([release-procedure.md](release-procedure.md)).

## 2. Why the release key splits the build in two

`Scripts/build_installer.py` today runs, in one go on the PC:

1. build the layout (cargo, native DLLs, VC runtime, notices)
2. Authenticode-sign the layout binaries (`--sign`, planned)
3. `br-sign manifest`: hash the layout into `integrity.json`, **sign with the release key** into `integrity.sig.json`
4. `br-sign pack`: stub + payload zip + trailer into `BetterRecall-Setup-<v>.exe`
5. Authenticode-sign the installer
6. `br-sign update`: hash the final installer into `update.json`, **sign with the release key**

The release key is needed at step 3 and step 6, with Authenticode on both sides of step 3. Signing everything on the PC at the end would mean the PC builds bytes that SignPath has to sign, which origin verification refuses. So the bytes are all made on CI, and the PC only signs two small JSON files:

```
CI  run A  "release-build"            PC                        CI  run B  "release-pack"             PC
---------------------------------     -----------------------   ----------------------------------    ----------------------------
tests + clippy + i18n check           ci_sign.py seal           checkout the signature commit          ci_sign.py update
build layout (unsigned)               - download seal artifact  download seal artifact from run A      - download release artifact
[env release-signing]                 - gh attestation verify   [env release-pack]                     - gh attestation verify
SignPath: sign layout binaries        - show version/files      verify integrity.sig.json vs trust     - check update.json hash
br-sign manifest --unsigned           - sign integrity.json     br-sign verify layout                  - sign update.json
  -> integrity.json                     with the release key    br-sign pack -> installer              - files ready for the release
upload "seal" artifact + attestation  - commit signature to     SignPath: sign installer                 procedure (sandbox test,
                                        release-sigs/<v>-<run>  br-sign update --unsigned                hand test, VT, publish)
                                        and push that branch    upload "release" artifact + attestation
                                      - start B on main
```

The signature commit sits on top of the exact commit run A built, so run B's checkout is "the repository plus two public signature files", and run B refuses to pack if its parent commit is not run A's commit.

## 3. Changes to `br-sign` (Rust, additive)

| Command | What it does | Key |
|---|---|---|
| `br-sign manifest <layout> --version V --unsigned` | writes `integrity.json` only (same bytes as the signed path) | none |
| `br-sign update --installer X --version V --out D --unsigned` | writes `update.json` only | none |
| `br-sign emergency --update U --class C --reason R --since V --out D` (from 0.7.1) | writes `emergency.json` only: version, SHA-256 of this `update.json`, class, reason, `emergencySince` ([release-procedure.md](release-procedure.md) section 7) | none |
| `br-sign sign-file <file> --kind integrity\|update --key K --trust T --version V [--classic-trust C] [--out D]` | signs the exact bytes of an existing `integrity.json` / `update.json` (from 0.7.1 also `emergency.json`, `--kind emergency`): `integrity.sig.json`, or `update.pq.sig.json` + `update.sig.json`, or `emergency.pq.sig.json` + `emergency.sig.json` (signed with its own leading bytes, and only next to the `update.json` it names); same active-key and channel checks as today | release key |
| `br-sign verify-file <file> --kind integrity\|update --trust T [--classic-trust C]` | checks a signature file against the trust chain; the key must be active, allowed on the version's channel, and the trust file not expired | none |

The existing `manifest` and `update` keep their behaviour; they call the same hash and sign halves.

## 4. Scripts

| Script | Where it runs | What |
|---|---|---|
| `Scripts/build_installer.py --trust <chain> --ci-stage layout` | CI run A, job `build` | the normal build (GenAI runtime, `dev_build.py --release` with the trust root, static-CRT `br-installer`, `br-sign`, `br-mcp`, trust-embedded check, no vcruntime import, stub CheckSum 0, tour, build stamp), stops before any signing; copies `br-sign.exe` and the stub to `tools/`, and the shipped exes with their PDBs (matched by GUID) to `symbols/` |
| `Scripts/ci_release.py trust --kind test/|release` | CI | lays out `trust/` + `trust-pq/`: the test chain from `ci/test-trust/`, or the release chain from the GitHub release `trust`, checked against `ci/trust-pins.json` |
| `Scripts/ci_release.py test-dlls` | CI job `checks` | stages the pinned native DLLs (GenAI included) flat into one folder for `BR_NATIVE_DIR` |
| `Scripts/ci_release.py seal` | CI run A, job `seal` | stub as `BetterRecall-Setup.exe`, `br-sign manifest --unsigned`, `build-info.json` (version, run id, commit, trust kind, integrity.json SHA-256) |
| `Scripts/ci_release.py release-flags -- <command>` | CI run A, job `build` | runs a command with the compiler flags of a release build (`build_env.shipped_env`), for the conformance layout and tests |
| `Scripts/ci_release.py check-request` | CI run B, job `request` | validates `ci/release-request/ci-request.json` (exact keys, formats, parent commit = built commit) |
| `Scripts/ci_release.py pack` | CI run B, job `pack` | checks the seal is the signed request, copies the signature in, `verify-file` + `br-sign verify`, `br-sign pack --trust`, notices; notes CRC, size and PDB of every packed exe in `build-info.json` |
| `Scripts/ci_release.py update` | CI run B, job `pack` | `br-sign update --unsigned`, hashes into `build-info.json` |
| `Scripts/ci_sign.py seal --run <id>` | PC | checks the run (workflow file, success, same repository; release: `workflow_dispatch` on `main`), downloads `seal-request`, `gh attestation verify`, checks the vault matches the run's trust kind, signs `integrity.json`, commits `ci/release-request/{integrity.sig.json, ci-request.json}` on top of the built commit (temporary git worktree), pushes `release-sigs/<v>-<run>` and starts run B on `main` for it; a test-chain run goes to `dry-run-sigs/<v>-<run>`, where the push starts run B. A valid signature that is already pushed is used again; `--no-push` stops before the push |
| `Scripts/release_emergency.py` (from 0.7.1) | CI + PC | the rules for an emergency release: class, reason, patch number only, changelog with critical fixes only, mark carried on to later releases of the same major.minor, after its signatures were checked and the signer said yes. `release-pack` has the inputs `emergency`, `emergency_class` and `emergency_reason` (off by default); `ci_sign.py` sends them, compares the result and signs it with the same passphrase |
| `Scripts/ci_sign.py update --run <id>` | PC | checks the run (release: release-pack started on `main`; test: a push to a `dry-run-sigs/` branch), downloads `release`, attestation check for the installer, `update.json` and `build-info.json`, checks `update.json` names the installer's size and SHA-256, downloads run A's `symbols` and checks every PDB against the exes inside the installer (through the exe records in `build-info.json`, tied to the installer by CRC and size, because Python 3.12 cannot unpack its zstd payload), signs `update.json` (`update.pq.sig.json` + `update.sig.json`); copies everything to `artifacts/release-ci/<v>/` (test chain: `artifacts/release-ci-test/<v>/`) |
| `Scripts/ci_sign.py release [--run <id>] [--test]` | PC | the whole round with one passphrase prompt: starts run A on `main` (or continues `--run`), waits, `seal`, waits for run B, `update`. After a stop at any point, `release --run <run A>` goes on from there |
| `Scripts/ci_sign.py pins [--check]` | PC | writes `ci/trust-pins.json` from the vault's public trust files; `--check` compares them with the GitHub `trust` release |
| `Scripts/ci_local.py build` / `sign` (0.7.1) | PC | the whole pipeline without GitHub, for a security fix that is not public yet: the steps of run A in a separate checkout without a remote, then seal, sign, pack and sign again. No push, no workflow, no `gh`, so there are no GitHub attestations; SignPath files are handed over by hand and compared with the built ones. `--test` uses the test trust chain. A change of the steps in `release-build.yml` has to be made here too; `--self-test` compares the two |
| `Scripts/run_tests.py` | CI job `checks`, PC | the test gate; `BR_TEST_LOG_DIR` sets the log folder, `BR_TEST_PASS_MINUTES` limits one cargo run (45 on CI, 90 by default). A crashed test program or a run stopped at the limit fails the job |

`ci_sign.py` uses the vault and passphrase handling of `release_keys.py` (passphrase asked in the terminal, handed to br-sign through `BR_SIGN_PASSPHRASE`, `br-sign key-check` first). It runs the br-sign built on the PC, never `tools/br-sign.exe` from a CI artifact. A run with the test chain is signed only with a vault whose chains are byte-identical to `ci/test-trust/`; a release run refuses that vault and checks the vault against `ci/trust-pins.json`.

What the PC trusts when it signs `integrity.json`: it cannot re-hash the layout itself (the layout stays on CI), so it relies on the run checks plus the GitHub build provenance attestation (Sigstore, tied to `release-build.yml` in this repository at the built commit). That is the same trust SignPath places in the run.

Trust files on CI: the release chain comes from the GitHub release tagged `trust` (`trust-1.json`, `trust-1.sig.json`, `trust-pq-1.json`, `trust-pq-1.sig.json`, plus later versions) and must match the SHA-256 pins in `ci/trust-pins.json`, committed by the maintainer. A dry run uses `ci/test-trust/`: a throwaway chain (owner "CI dry run (throwaway)") whose private keys exist only in a scratch folder on the PC that made them, never in the repository. A build with that chain embedded trusts only throwaway keys and is never published.

## 5. Workflows

`.github/workflows/release-build.yml` (run A)
- Triggers: `workflow_dispatch` (input `trust: release | test`), and a push to the branch `ci/dry-run` (always `test`). A workflow has to be on the default branch before `workflow_dispatch` can start it, so the push trigger lets the pipeline be tried from a branch before it is merged.
- `setup` (ubuntu): picks the trust kind; `release` only from `main`, and only when the environment `release-signing` exists with a required reviewer (so a missing environment is never created unprotected by a job that names it). When GitHub does not answer that question, the run stops and prints the API answer.
- `checks` (windows): i18n check (UI and Setup), clippy `-D warnings`, `run_tests.py`; test log uploaded as `test-log`.
- `build` (windows): GenAI runtime, trust chain, `build_installer.py --ci-stage layout`; uploads `layout-unsigned` (SignPath input), `tools` (br-sign, stub, build stamp) and `symbols` (exes and PDBs). After the uploads it rebuilds agent, worker, CLI and MCP without the trust chain into a second layout (through `ci_release.py release-flags`, which sets the path flags of a release build, so only the crates that embed trust compile again) and runs the `br-conformance` tests on it: the harness swaps the UI for a stand-in and has no release signature, which a build with a trust chain refuses. A failure stops a release; a test run goes on.
- `seal` (windows, needs all three; `checks` may fail only on a test run): environment `release-signing` for release; SignPath signs `layout-unsigned` when configured, else the unsigned layout is used with a warning; `ci_release.py seal`; attestation for `integrity.json`; uploads `seal-layout` (input of run B) and `seal-request` (`integrity.json` + `build-info.json`, for the PC).

`.github/workflows/release-pack.yml` (run B)
- Triggers: `workflow_dispatch` on `main` with the input `sig_branch` (release, started by `ci_sign.py`), and a push to `dry-run-sigs/**` (always the test chain). A pushed branch runs its own copy of the workflow, so a release never starts from a push.
- `request` (ubuntu): the run is on `main` with a `release-sigs/<v>-<run>` branch, or a push to `dry-run-sigs/<v>-<run>`; the signature branch is checked out as data next to the workflow's own commit; the signature commit has one parent and changes exactly `ci/release-request/ci-request.json` and `ci/release-request/integrity.sig.json`; `check-request`; the build run is `release-build.yml`, succeeded, built the parent commit, not from a fork; release: `workflow_dispatch` on `main`, the built commit is in the history of `main`, and the environment `release-pack` allows `main` and nothing else.
- `pack` (windows): environment `release-pack` for release (no reviewer, `main` only); checks out the signature commit that `request` checked (by hash); downloads `seal-layout` from run A (`actions: read`); trust chain; `ci_release.py pack`; SignPath on the installer when configured; `ci_release.py update`; attestation for the installer, `update.json` and `build-info.json`; uploads `release`.

Permissions: `permissions: {}` at the top; `contents: read` per job; `actions: read` where run A's data or an environment is read; `id-token: write` + `attestations: write` only in `seal` and `pack`. Checkout with `persist-credentials: false`. All actions pinned to a commit: `actions/checkout` v7.0.1, `actions/upload-artifact` v7.0.2, `actions/download-artifact` v8.0.2, `actions/attest-build-provenance` v4.2.2, `signpath/github-action-submit-signing-request` v2. A release build uses no compiler cache: anything that runs in `checks` on `main` could write to a shared cache, and the release would link it unseen, so `build` compiles every crate itself (about 28 minutes). Test builds use sccache, and `checks` uses sccache and a dependency cache. What a release does restore from a cache are downloads (the GenAI zip and the NuGet packages), each checked against its pinned hash.

Authenticode per file: SignPath signs only BetterRecall's own unsigned binaries, listed in `ci/signpath/layout.xml` (the 5 exes and the 4 AVIF/JPEG XL codec DLLs); the 37 vendor-signed DLLs keep their vendor signature and the stub copy `BetterRecall-Setup.exe` stays unsigned, as on the PC (`build_installer.py --sign`). `ci/signpath/installer.xml` signs the packed installer. With SignPath on, `ci_release.py seal --require-authenticode` refuses a layout where one of the listed files is not validly signed, and `update --require-authenticode` refuses an unsigned installer, so a SignPath step that silently signed nothing cannot reach the release key. No file gets its own release-key signature: every file's SHA-256 is in `integrity.json`, signed once.

Symbols: `Scripts/symbolize_crash.py` maps the `Module.exe+0xOFFSET` lines of a tester's log to functions only with the PDB of that exact build, and a rebuild gets another GUID. `ci_sign.py update` therefore keeps them in `artifacts/release-ci/<v>/symbols/`; for a CI release run `symbolize_crash.py --layout artifacts/release-ci/<v>/symbols <log>`. The folder is never attached to a release.

Artifacts expire after 3 days (`layout-unsigned`, `tools`, `installer-unsigned`), 7 days (`seal-layout`, `seal-request`, `release`, `test-log`, `conformance-log`) or 14 days (`symbols`): run B and `ci_sign.py update` must happen within a week of run A.

## 6. Tests on CI

- `cargo test --workspace` with `BR_TEST_TMP` and `BR_NATIVE_DIR` set, then the 22 timing tests from `Scripts/timing_tests.txt` with `--test-threads=1`, like `run_tests.py`.
- The conformance tests (real agent and worker over their pipes) run in the `build` job with `BR_REQUIRE_LAYOUT=1`, which turns a missing layout into a failure. In `checks` there is no layout, so they only count as passed there; `run_tests.py` prints how many did (`NOT RUN`).
- A hang adds at most 45 minutes, also when a failed test hangs on its retry: `run_tests.py` stops there, names the test that was still running and fails. The job limits (75 minutes for `checks`, 60 for `build`) are the backstop.
- Expected gaps on a GitHub runner (no GPU, NPU, Windows Hello, OCR language packs): those tests already skip or are `#[ignore]`. Tests that still fail on the runner but pass on the PC are listed in the report of the dry run, not edited (test-edit rule 3 needs the maintainer).
- `cargo clippy --workspace --all-targets -- -D warnings` and `i18n_catalog.py check`.

## 7. Dry run (test keys only)

1. Make a throwaway vault in a scratch folder outside the repository (`release_keys.py ceremony --vault ... --pq` with a dummy passphrase through `BR_SIGN_PASSPHRASE`); its public trust files go to `ci/test-trust/`.
2. Push `ci/pipeline` to `ci/dry-run`: run A builds with the test trust.
3. `ci_sign.py seal --run <id> --vault <throwaway vault>` signs with the test key and pushes `dry-run-sigs/<v>-<run>`: that push starts run B from the pushed copy of the workflow, so this works before the pipeline is on `main` (`workflow_dispatch` does not).
4. `ci_sign.py update --run <id>` signs `update.json` with the test key.
   `ci_sign.py release --test --run <id> --vault <throwaway vault>` does steps 3 and 4 in one go.
5. Result checked: installer and `update.json` verify against the test chain; the installer's byte layout matches a local `build_installer.py` build of the same commit apart from embedded trust and timestamps (report says what differs).

Nothing from the dry run is published or kept as a release asset. The test branches are deleted afterwards; the report lists anything left.

## 8. Maintainer steps

AI agents and contributors do none of these.

1. Read the workflows and scripts (SignPath's reviewers will too).
2. Create the environments (Settings > Environments): `release-signing` with required reviewer = maintainer, "Prevent self-review" **off** (single maintainer), deployment branches: `main`; `release-pack` with no reviewer, deployment branches and tags: "Selected branches and tags", `main` only (run B stops when it finds anything else).
3. Commit the real public trust pins (done, `dcf065ed`): `python Scripts/ci_sign.py pins --check` writes `ci/trust-pins.json` from the vault and compares it with the `trust` release. Repeat after every new trust file (renewal, rotation, revocation): CI knows a revoked key only from this file, and `ci_sign.py` refuses to sign while it differs from the vault.
4. Merge `ci/pipeline` into `main` (done, `0c79c23a`), then remove the `ci/dry-run` push trigger (or keep it for future pipeline changes).
5. Apply to SignPath Foundation; when approved, add environment secrets `SIGNPATH_API_TOKEN` and variables `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG`, `SIGNPATH_POLICY_SLUG` (both environments), `SIGNPATH_LAYOUT_CONFIG`, `SIGNPATH_INSTALLER_CONFIG`. The Authenticode steps turn on by themselves when the variables exist.
6. Branch ruleset (later, SignPath source policies): protect `main` (no force push, PR required).
7. First real run: `python Scripts/ci_sign.py release` (passphrase once; approve the seal job on GitHub when asked), then the release procedure from step 2 (sandbox test) on the CI installer in `artifacts/release-ci/<v>/`. If it stops halfway, `release --run <run A>` goes on. `seal --run` and `update --run` stay available to redo one half.

## 9. Open questions

- A security fix has to be signed before its code is public (quiet route in [release-procedure.md](release-procedure.md), section 7). Ask SignPath how that works with their check of the build's origin.
- SignPath origin verification of run B: its input is run A's artifact plus a signature commit. Ask SignPath to confirm this counts as one verified build, or whether they want the installer signed in the same run as the build (then the release key signature would have to arrive while run A waits, which GitHub cannot do without polling).
- Runner disk: a clean release build plus a debug test build may not fit on one runner; the jobs are split for that reason. Measurements are in the dry-run report.
- The installed `BetterRecall-Setup.exe` stays unsigned ([release-signing.md](release-signing.md), 1.0 follow-up), also with SignPath.
