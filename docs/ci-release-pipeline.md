# CI release pipeline (GitHub Actions)

Written 2026-12-21. Status: plan, plus a first implementation on branch `ci/pipeline` built and dry-run with throwaway test keys only. The real release key, the real trust files' private halves and SignPath are wired in by the maintainer (steps in section 8). Gate: `docs\v0.8.0-plan.md` section 0 (pipeline moved into CI before 0.8.0 work starts).

## 1. Goals and rules

- The build that ships comes from GitHub Actions, from the public repository, on GitHub-hosted Windows runners. That is what SignPath Foundation needs to sign it (origin verification: every job before a signing request runs on a GitHub-hosted runner, and the file to sign is a workflow artifact).
- CI runs only when the maintainer starts it: before a release or before a hand-test round. No schedule, no build on every push, no pull-request trigger.
- Two signatures stay with the maintainer:
  - **Release key** (ECDSA P-256 + ML-DSA-65, `docs\key-trust.md`): signs `integrity.json` and `update.json`. It never goes to CI, not even encrypted. The maintainer signs on his PC and CI only receives the signature files, which are public data.
  - **Approval**: every CI job that signs (SignPath) or packs a release runs in the GitHub environment `release-signing` with the maintainer as required reviewer. Nothing is signed without his click.
- **Authenticode** comes from SignPath Foundation, called from CI. Until SignPath approves the project, those steps are skipped and say so.
- The PC build paths stay as they are: `python Scripts/release_keys.py sign` (release signed on the PC) and `python Scripts/build_installer.py --dev` / `dev_build.py` (dev testing). The CI path is added next to them, not instead of them.
- GitHub Actions safety: third-party actions pinned to a full commit hash; `permissions: {}` at the top of every workflow and the least each job needs; no `pull_request_target`, no workflow that a fork can trigger gets a secret; SignPath secrets are environment secrets of `release-signing` only, so an unapproved job never sees them.
- Agents never push to `main`, never tag, never publish a release. Publishing stays manual on the PC (`docs\release-procedure.md`).

## 2. Why the release key splits the build in two

`Scripts\build_installer.py` today runs, in one go on the PC:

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
[env release-signing]                 - gh attestation verify   [env release-signing]                  - gh attestation verify
SignPath: sign layout binaries        - show version/files      verify integrity.sig.json vs trust     - check update.json hash
br-sign manifest --unsigned           - sign integrity.json     br-sign verify layout                  - sign update.json
  -> integrity.json                     with the release key    br-sign pack -> installer              - files ready for the release
upload "seal" artifact + attestation  - commit signature to     SignPath: sign installer                 procedure (sandbox test,
                                        release-sigs/<v>-<run>  br-sign update --unsigned                hand test, VT, publish)
                                        and push that branch    upload "release" artifact + attestation
                                        (this push starts B)
```

The signature commit sits on top of the exact commit run A built, so run B's checkout is "the repository plus two public signature files", and run B refuses to pack if its parent commit is not run A's commit.

## 3. Changes to `br-sign` (Rust, additive)

| Command | What it does | Key |
|---|---|---|
| `br-sign manifest <layout> --version V --unsigned` | writes `integrity.json` only (same bytes as the signed path) | none |
| `br-sign update --installer X --version V --out D --unsigned` | writes `update.json` only | none |
| `br-sign sign-file <file> --kind integrity\|update --key K --trust T --version V [--classic-trust C] [--out D]` | signs the exact bytes of an existing `integrity.json` / `update.json`: `integrity.sig.json`, or `update.pq.sig.json` + `update.sig.json`; same active-key and channel checks as today | release key |
| `br-sign verify-file <file> --kind integrity\|update --trust T [--classic-trust C]` | checks a signature file against the trust chain | none |

The existing `manifest` and `update` keep their behaviour; they call the same hash and sign halves.

## 4. Scripts

| Script | Where it runs | What |
|---|---|---|
| `Scripts\ci_release.py layout` | CI run A | stage GenAI runtime (pinned zip), `dev_build.py --release` with the trust root, static-CRT build of `br-installer`, `br-sign`, `br-mcp`, the same checks as `build_installer.py` (trust embedded, no vcruntime import in stub/MCP, stub CheckSum 0), tour, build stamp; puts `br-sign.exe` and the stub under `tools\` |
| `Scripts\ci_release.py seal` | CI run A | copies the stub to `BetterRecall-Setup.exe`, `br-sign manifest --unsigned` |
| `Scripts\ci_release.py pack` | CI run B | copies the signature in, `verify-file` + `br-sign verify`, `br-sign pack --trust`, notices |
| `Scripts\ci_release.py update` | CI run B | `br-sign update --unsigned` |
| `Scripts\ci_stage_test_dlls.py` | CI tests job | unpacks the pinned NuGet packages and the GenAI DLLs into one folder for `BR_NATIVE_DIR`, so the test binaries find `sqlite3mc`, `onnxruntime`, `openvino` |
| `Scripts\ci_sign.py seal --run <id>` | PC | download + attestation check + sign `integrity.json` + commit/push `release-sigs/<v>-<run>` |
| `Scripts\ci_sign.py update --run <id>` | PC | download + attestation check + sign `update.json`; writes the release files to `artifacts\release-ci\<v>\` |

`ci_sign.py` uses the vault and passphrase handling of `release_keys.py` (passphrase asked in the terminal, handed to br-sign through `BR_SIGN_PASSPHRASE`). It also runs `br-sign key-check` before signing.

Trust files on CI: the public `trust-N.json` / `trust-pq-N.json` chains are downloaded from the GitHub release tagged `trust` and checked against SHA-256 pins committed in `ci\trust-pins.json`. A dry run uses `ci\test-trust\` instead: a throwaway chain whose private keys exist only on the machine that made it, never in the repository.

## 5. Workflows

`.github/workflows/release-build.yml` (run A)
- Triggers: `workflow_dispatch` (input `trust: release | test`), and a push to the branch `ci/dry-run` (always `test`). A workflow has to be on the default branch before `workflow_dispatch` can start it, so the push trigger lets the pipeline be tried from a branch before it is merged.
- Jobs: `checks` (tests, clippy, i18n) and `build` (layout) in parallel; `seal` needs both and runs in `release-signing` (for `trust: release`).
- Outputs: artifact `seal-<v>` (layout + `integrity.json` + `tools\`), provenance attestation for `integrity.json`.

`.github/workflows/release-pack.yml` (run B)
- Trigger: a push to a branch `release-sigs/**` (the maintainer's signing push). Reads `ci-request.json` from that commit: build run id, version, trust kind.
- Job `pack` in `release-signing` (for `trust: release`): checks that the run A head commit is the parent commit, downloads the seal artifact from run A, verifies, packs, SignPath, `update.json`.
- Outputs: artifact `release-<v>` (installer, notices, `update.json`, build stamp), provenance attestation for the installer and `update.json`.

Permissions: `contents: read` everywhere; `actions: read` where another run's artifact is downloaded; `id-token: write` + `attestations: write` only in the job that attests.

## 6. Tests on CI

- `cargo test --workspace` with `BR_TEST_TMP` and `BR_NATIVE_DIR` set, then the 22 timing tests from `Scripts\timing_tests.txt` with `--test-threads=1`, like `run_tests.py`.
- Expected gaps on a GitHub runner (no GPU, NPU, Windows Hello, OCR language packs): those tests already skip or are `#[ignore]`. Tests that still fail on the runner but pass on the PC are listed in the report of the dry run, not edited (test-edit rule 3 needs the maintainer).
- `cargo clippy --workspace --all-targets -- -D warnings` and `i18n_catalog.py check`.

## 7. Dry run (done by the agent, test keys only)

1. Throwaway vault in `K:\scratch` (`release_keys.py ceremony --vault ... --pq` with a dummy passphrase through `BR_SIGN_PASSPHRASE`); its public trust files go to `ci\test-trust\`.
2. Push `ci/pipeline` to `ci/dry-run`: run A builds with the test trust.
3. `ci_sign.py seal --run <id> --vault K:\scratch\...` signs with the test key and pushes `release-sigs/<v>-<run>`: run B packs.
4. `ci_sign.py update --run <id>` signs `update.json` with the test key.
5. Result checked: installer and `update.json` verify against the test chain; the installer's byte layout matches a local `build_installer.py` build of the same commit apart from embedded trust and timestamps (report says what differs).

Nothing from the dry run is published or kept as a release asset. The test branches are deleted afterwards; the report lists anything left.

## 8. Maintainer steps (not done by agents)

1. Read the workflows and scripts (SignPath's reviewers will too).
2. Create the environment `release-signing` (Settings > Environments): required reviewer = maintainer, "Prevent self-review" **off** (single maintainer), deployment branches: `main` and `release-sigs/**`.
3. Commit the real public trust pins: `python Scripts\ci_sign.py pins` writes `ci\trust-pins.json` from the `trust` release.
4. Merge `ci/pipeline` into `main` when happy, then remove the `ci/dry-run` push trigger (or keep it for future pipeline changes).
5. Apply to SignPath Foundation; when approved, add environment secrets `SIGNPATH_API_TOKEN` and variables `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG`, `SIGNPATH_POLICY_SLUG` (release-signing), `SIGNPATH_LAYOUT_CONFIG`, `SIGNPATH_INSTALLER_CONFIG`. The Authenticode steps turn on by themselves when the variables exist.
6. Branch ruleset (later, SignPath source policies): protect `main` (no force push, PR required).
7. First real run: Actions > release-build > Run workflow (`trust: release`), approve, then `python Scripts\ci_sign.py seal --run <id>`, approve run B, `python Scripts\ci_sign.py update --run <id>`, then the release procedure from step 2 (sandbox test) on the CI installer.

## 9. Open questions

- SignPath origin verification of run B: its input is run A's artifact plus a signature commit. Ask SignPath to confirm this counts as one verified build, or whether they want the installer signed in the same run as the build (then the release key signature would have to arrive while run A waits, which GitHub cannot do without polling).
- Runner disk: a clean release build plus a debug test build may not fit on one runner; the jobs are split for that reason. The dry run measures it.
- The installed `BetterRecall-Setup.exe` stays unsigned (`docs\release-signing.md`, 1.0 follow-up), also with SignPath.
- `docs/recall-gate/*.md` is compiled in but is not in `BUILD_INPUTS` of the build stamp; fixed in the same branch.
