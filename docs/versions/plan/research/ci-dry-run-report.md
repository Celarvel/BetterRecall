# CI release pipeline: dry-run report

Written 2026-12-22. Branch `ci/pipeline` (pipeline: `docs\procedures\ci-release-pipeline.md`). Every run used the throwaway test trust chain (`ci\test-trust\`) and a throwaway vault in `K:\scratch`; no real key, secret or release was touched, nothing was pushed to `main`, no tag, no release.

## 1. Runs

| Run | What | Result | Runner minutes |
|---|---|---|---|
| 50829376891 | first try | failed in 30 s: `python -I` drops the script folder from the import path | ~1 |
| 50829892238 | full, no cache | build 27.5 min ok, seal ok; checks: 2443 passed, 3 failed (runner-only) | ~53 |
| 50837046651 | checks only, fills rust-cache | 37 min (incl. 4 min cache save); same 3 failures (old test code) | ~37 |
| 50844666114 | full, sccache cold | build 21 min, seal ok; checks 40 min: 2446 passed, 0 failed, 22 ignored | ~62 |
| 50853131198 | full, caches warm | build 7.6 min (sccache 971 hits, 63 misses), seal ok; checks 22.6 min (rust-cache full match, clippy 1.9 min, tests 19 min): 2446 passed, 0 failed, 22 ignored | ~31 |
| 50858714183 | release-pack on the warm run (push of `release-sigs/0.7.0-beta-50853131198`) | request + pack ok in about 2 min: signature checked, 148.7 MB installer packed, `update.json` written, both attested | ~3 |
| 50861860931 | checks only, after the scrypt fix | checks 12.5 min (clippy 1.7, tests 9.4): 2446 passed, 0 failed, 22 ignored | ~13 |

Runner minutes used for this work after the 400-minute grant (from run 50837046651 on): about 146.

## 2. Signing round trip (PC side, test keys)

- `ci_sign.py seal --run 50829892238 --no-push`: run checks, `gh attestation verify` of `integrity.json` (Sigstore, `release-build.yml`), vault/trust-kind match, `sign-file`, `verify-file`: all ok.
- Run B's steps run locally on run A's real `seal-layout` artifact: `verify-file`, `br-sign verify` of the 1112-file layout, `pack` (148.7 MB installer, 1115 files), `update --unsigned`, then `sign-file` + `verify-file` of `update.json` against both chains: all ok.
- `ci_sign.py release --test --run 50853131198` (one passphrase prompt; the dry run fed it through `BR_SIGN_PASSPHRASE`): run checks, attestation, sign + push of `release-sigs/0.7.0-beta-50853131198`, then it stopped with a 404. The run lookup used `/actions/workflows/release-pack.yml/runs`, which GitHub answers only for workflows on the default branch. Run B had started and passed anyway. Fixed in 0cbd878 (filters `/actions/runs` by workflow path; checked against both real runs). `ci_sign.py update --run 50858714183` then finished the round trip: both attestations ok, installer hash + size match, Authenticode reported NOT SIGNED (SignPath off), `update.json` signed and verified on both chains, files in `artifacts\release-ci-test\0.7.0-beta`. On a real release after merge, `ci_sign.py release` runs all of this from one prompt.

## 3. Findings and fixes

| Finding | Cause | Fix (commit) |
|---|---|---|
| `pipe_security_denies_network_and_is_protected`, `security_descriptor_has_deny_network_user_only_and_medium_label` fail on GitHub | the runner account is the built-in Administrator; SDDL prints it as `LA`, the tests looked for the SID string. Product code correct (it only builds SDDL) | tests compare the user in SDDL form (bfcf75d) |
| `i3_silent_e2e_verify_failure_exits_9_with_app_installed` exits 0 on GitHub | no GPU = weak PC = Lite preselected on a fresh silent install, so the corrupted Full model is never fetched. Product correct | test pins `/edition=full` and the Windows build (bfcf75d) |
| local `run_tests.py` hung 1 h 47 min after its main pass (2425 passed, 0 failed) | a process started during the run kept the inherited stdout pipe open, so the runner never saw end-of-output | cargo output goes to the log file, not a pipe (bfcf75d) |
| orphan `engine_tests-f1d84fd80f34a557.exe` running since 2026-12-21 00:32 on the PC | a test binary from an earlier run that never exited; not investigated further | left running; check it after the exam pause |
| `checks` did not get faster with sccache on the first cached run | sccache changed rust-cache's key (`RUSTC_WRAPPER`), and the sccache server idled out during the 27-min test phase | key now stable; `SCCACHE_IDLE_TIMEOUT=0` (this branch) |
| `ci_sign.py release` stopped with HTTP 404 after pushing the signature branch | per-workflow runs API only knows workflows on the default branch; the pipeline is not on `main` yet | filter `/actions/runs` by workflow path (0cbd878) |
| tests took 19 min with warm caches | br-sign key files use scrypt, built unoptimised in debug; `pq_cli_tests` 486 s, `trust_cli_tests` 76 s | scrypt, salsa20, pbkdf2 at opt-level 3 in the dev profile (0cbd878); tests 9.4 min |

## 4. Speed

Measured from run 50829892238's log: the release build's critical path is br-ui (gpui-ce family plus br-ui itself, 24.5 of 27.5 min; br-ui alone 6.5 min). `dev_build.py` builds br-ui (crt-static target) and the other binaries (normal target) at the same time on 4 cores, so shared dependencies compile twice. Vendoring gpui-ce is not the cause: `[patch.crates-io]` compiles the same source crates.io would.

Caching in place:
- `checks`: Swatinem/rust-cache (dependencies) + sccache (content-hashed, also the workspace and vendored gpui-ce crates).
- `build`: sccache only, and since the sweep 20 fixes only for test builds (section 5). It hashes every compiler input (sources, flags, env the build scripts read), so a changed file can never reuse a stale object; a whole-target-dir cache was rejected because cargo decides freshness by file times, which a fresh checkout resets, and a wrong guess would ship stale code in a signed build. Binary crates (br-ui, br-agent, ...) and linking are never cached by sccache, so a run that changes br-ui still pays its ~6.5 min.
- Downloads (GenAI zip, NuGet packages; both SHA-checked) cached.

Result, per job:

| Job | No cache (50829892238) | sccache cold (50844666114) | Warm (50853131198) |
|---|---|---|---|
| build: "Build the layout" | 27.4 min | 20.9 min | 6.7 min |
| checks: clippy | 4.6 min | 7.5 min (sccache cold) | 1.8 min |
| checks: tests | 18.9 min | 26.7 min (sccache cold) | 19.1 min |

With warm caches the build job is no longer the long one; the checks job is, and its time is test execution, not compiling (test compile 5 min). The test step's binaries together run 815 s; `br-sign` `pq_cli_tests` alone is 486 s, `trust_cli_tests` 76 s, `br-osintegrity` `ignore_tests` 55 s. Cause: br-sign key files are PKCS#8 PBES2 with scrypt, and scrypt was not in the workspace's list of crates optimised in debug builds, so one encrypted keygen took 19 s. Fixed in 0cbd878: `scrypt`, `salsa20`, `pbkdf2` at `opt-level = 3` in `[profile.dev.package.*]`, next to argon2/aes. Release builds are unchanged. Locally `pq_cli_tests` went from 252 s to 7.6 s; on the runner (run 50861860931) to 11.6 s and `trust_cli_tests` to 1.5 s, the checks job 22.6 → 12.5 min (tests 19.1 → 9.4 min), with 2446 passed, 0 failed, 22 ignored. `ignore_tests` takes 0.01 s locally; its 55 s on the runner was not investigated.

A full dry run cost about 8 min build + 12.5 min checks (parallel jobs; ~21 runner minutes) + ~3 min release-pack; the conformance step added since then comes on top. A real release builds without sccache (about 28 min) and then runs the conformance tests on a second layout (5 min in the dry run of section 7, with sccache; a release compiles without it), so ~50 runner minutes plus release-pack.

## 5. Changed after these runs

Ran on GitHub for the first time in the dry run of section 7.

- Run B (`release-pack`) starts by `workflow_dispatch` on `main` for a release, and from a push to `dry-run-sigs/**` for a dry run. The runs above used a push to `release-sigs/**` for both.
- `ci_sign.py release --run <run A>` goes on after a stop at any point: it uses the signature that is already pushed and the run B that already works on it. New runs are found by their id, not by the PC clock.
- `run_tests.py` fails when a test program crashes next to a flaky test, and stops a hung run after 45 minutes. Job limits: `checks` 75 minutes, `build` 60.
- The build job uploads the PDBs of the shipped exes as `symbols`; `ci_sign.py update` downloads them and refuses to sign when one does not match the installer.
- The passed counts in section 1 include 39 conformance tests that found no built layout and did nothing. They now run in the build job on a layout without the trust chain. Their first run on GitHub had one failure (section 7); that step does not stop a test run, but it stops a release.
- A release build no longer uses sccache: `checks` writes to the same cache, so a poisoned object could have reached a signed binary. Dry runs keep it.

## 6. Left for the maintainer

- Section 8 of `docs\procedures\ci-release-pipeline.md`: environments `release-signing` (reviewer) and `release-pack` (no reviewer, `main` only), `ci_sign.py pins`, SignPath application and the two artifact configurations in `ci\signpath\`, merge.
- `Scripts\Scripts.md` needs lines for `Scripts\ci_release.py` and `Scripts\ci_sign.py` (not edited: it has uncommitted changes in the main checkout).
- `docs\versions\plan\v1.0.0-plan.md` (working copy, not staged): two new 3.1 items (signed installed stub copy; automated release checks with error logging).
- Architecture docs (`E:\System Architecture Documentation\BetterRecall\`) are updated when `ci/pipeline` is merged; until then the scripts exist only on that branch.
- Test branches: `release-sigs/0.7.0-beta-50853131198` deleted. Left: `ci/pipeline` (the work) and `ci/dry-run` (synthetic test commits; delete it once the pipeline is merged).

## 7. Dry run after the review (2026-12-22)

`v070` at 7aee4927 merged into `ci/pipeline`, review fixes in 442396d6. Test keys only.

| Run | What | Result | Runner minutes |
|---|---|---|---|
| 51046655675 | release-build, full | green; build 13 min (layout 7.1, conformance 4.9), checks 15 min (clippy 5.4, tests 7.3; compiler cache cold because the debug settings changed): 2555 passed, 0 failed, 22 ignored; conformance 44 passed, **1 failed** | ~29 |
| 51049934318 | release-pack, from the push to `dry-run-sigs/` | green | ~3 |

`ci_sign.py release --test --run 51046655675` did the round trip from one prompt: attestations (now tied to the commit), both signatures, installer hash and size, 6 PDBs matched.

**Review findings, fixed in 442396d6:** the packing gate accepted a signature from a revoked or retired release key; a trust file missing from `ci\trust-pins.json` went unnoticed; attestations were not tied to the commit; Setup translations were not checked; Clippy and tests compiled with different debug settings.

**Fixed after the run, not yet run on GitHub.** `worker_exe_real_mode_loads_runtimes_under_hardening` failed on GitHub on both tries, which would stop a real release. It expected the worker to report `OpenVINO`. A runner has no Intel GPU or NPU, so the worker picks the plain CPU engine, as designed (`device_selection.rs`). OpenVINO itself loaded there (`OpenVINO 2026.4.1 ... devices [CPU]`). The test now reads that log line: with a GPU or NPU in the list it still expects `OpenVINO`, without one it expects another engine (edit approved by the maintainer). On the PC all 45 conformance tests pass; the runner branch gets its first real run in the next dry run.

**Compared with a PC build of the same commit and trust chain** (`build_installer.py --ci-stage layout`):

- Same 1111 files in both layouts, 1095 of them byte-identical.
- The other 16: our 5 exes, the 10 Visual C++ runtime DLLs (5 in the root, 5 in `worker\`) and the notice line that names the runtime version.
- Cause: GitHub builds with MSVC 14.52, the PC has 14.44. The exes have the same size, security flags and subsystem; they differ in the C runtime parts linked in.
- So the installer CI publishes was not the one hand-tested on the PC.

**Compared again on 2026-12-23, after the PC got the same build tools (MSVC 14.52.37025):**

- Same 1111 files, 1106 byte-identical. The 10 runtime DLLs and the notice line now match.
- Only our 5 exes still differ. The linker and every C/C++ tool version recorded in them are the same, and so is the size of the code section.
- Found difference: the folder of the Rust packages is embedded in panic messages (`C:\Users\<name>\.cargo\...`, 1806 times in the UI exe), and it has another length on GitHub, which shifts the data after it. Build times differ too. Not proven to be the only cause: that needs a build with the paths mapped to a fixed name.
- An installer built on the PC therefore contains the Windows user name of the builder; one built by GitHub does not. Since 0.7.0 (`966c960b`) release builds leave such paths out (`--remap-path-prefix`), on the PC and in CI. The two builds have not been compared again since.
- Hand-test the CI installer before publishing all the same.

## 8. Cost of a release (2026-12-22)

Run 51059054790 on `ci/dry-run` (approved by the maintainer), test keys only, green. It changed all 225 Rust files that the last 250 commits touched, plus a new public constant in 9 crates, so dependent crates compile again. The dependencies (`Cargo.lock`) did not change. One extra job built without any compiler cache, as a real release does.

| Job | With cache | Without (real release) |
|---|---|---|
| checks (Clippy, all tests) | 10.2 min | 15.2 min (run 51046655675) |
| build (layout, end-to-end tests) | 17.9 min (layout 12.0) | 23.6 min (layout 18.0; an earlier run needed 27.4 for the layout) |
| seal | 0.9 min | 0.9 min |
| release-pack (second run) | - | 2.4 min |

- `checks` and `build` run at the same time, so a release takes about **27 to 37 minutes** of machine time. The approval on GitHub and, later, SignPath's approval come on top.
- The number of commits does not matter: a release build compiles everything from scratch on purpose.
- Tests: 2555 passed, 0 failed, 22 ignored; one flaky test (`a_response_that_breaks_off_is_an_error`) passed when run alone. End-to-end tests: 45 of 45 in both builds, so the test changed in 6592783f also passes on a runner without an Intel GPU or NPU.
- Billing: the repository is public and uses standard runners, so these runs are not charged. The cache limit (10 GB) only affects speed.
