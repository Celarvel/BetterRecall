# Build and tests

This page describes how to build BetterRecall, how to test it and which scripts exist.

## What it does

One Python script builds all programs into a folder that can be started without an installation. Tests run with a second script. A development build uses its own data folder, so it cannot touch a real history. Releases are built with other scripts and signed, see the [release procedure](../procedures/release-procedure.md).

## How it works

**You need** Windows 11, Visual Studio Build Tools with C++ and a Windows SDK, Rust (the version in `rust/rust-toolchain.toml` is installed by itself) and Python 3.

```powershell
python Scripts/dev_build.py            # build into artifacts\dev
python Scripts/dev_build.py --run      # build and start with a separate data folder
python Scripts/run_tests.py            # all tests
python Scripts/run_tests.py -p br-core # tests of one crate
```

**Workspace.** All Rust code is one Cargo workspace in `rust/`. The version number is in `rust/Cargo.toml` only. Libraries of other makers come from fixed NuGet packages, checked by hash (`Scripts/native_deps.py`). The image and video libraries are in `native/`.

**Development builds** carry a marker file. They refuse the normal data folder, have no key list, do not check their files and cannot update.

**Tests.**

- Unit tests are in the crates. They use temporary folders and make no internet requests.
- `br-conformance` starts the built programs and talks to them through the pipes, like a user or a script does.
- A test exists because of a fixed fault or a checked behaviour. Its first line says which one, and the text is printed when it fails. See [tests](../procedures/tests.md).
- Every release is also checked by hand, see [hand checks](../procedures/hand-checks.md).

**Speed.** Measured on 2026-12-27 on a PC with 20 threads, for the window, the core, the shared types and the agent (2748 tests), after a change in the core:

| Step | Before | Now | Why |
|---|---|---|---|
| Build the tests | 62 s | 14 to 17 s | Incremental builds, 12 jobs instead of 4 |
| Build after a change in the window only | 23 s | 6 to 8 s | Same |
| Run the tests | about 460 s | about 100 s | Several test programs at once, and libraries are built with `opt-level = 1` in test builds |
| First build from nothing | 145 s | 258 s | Price of the optimized libraries, once per build folder |

The test step of the build pipeline, tried on this PC with 4 cores like the build server (0.7.1, all tests, libraries built before): 595 s before, 355 s now. Other builds ran at the same time, so the numbers are rough, and it hasn't been measured on GitHub yet. The order of the release build stayed: two other orders took as long (245 s, 248 s and 251 s).

Tried and not kept: the linker `rust-lld` (13 s instead of 14 s). A first build with other settings, or for one part only instead of several, compiles the libraries once more.

**Models.** Tests use made-up results unless the real models are installed. The scripts in `Scripts/models` make the model files from their sources.

### Scripts

| Script | Purpose |
|---|---|
| `Scripts/dev_build.py` | Builds all programs into a folder for development. The interface and the rest are built side by side |
| `Scripts/build_installer.py` | Builds, signs and packs Setup. `--handcheck` makes a build for hand checks |
| `Scripts/native_deps.py` | Loads the libraries of other makers and checks their hashes |
| `Scripts/release_layout.py` | Puts the release folder together with licences and Visual C++ files |
| `Scripts/release_keys.py` | Creates, shows and uses the release keys |
| `Scripts/handcheck_keys.py` | The separate key for hand-check builds (0.7.0) |
| `Scripts/ci_release.py` | Steps of the release build by GitHub (0.7.0), with `.github/workflows/release-build.yml` and `release-pack.yml` |
| `Scripts/ci_sign.py` | Signs a release that GitHub built, from the maintainer's PC (0.7.0) |
| `Scripts/release_emergency.py` | Rules for emergency releases (0.7.1) |
| `Scripts/ci_local.py` | Runs the steps of the GitHub release build on the PC, for security fixes whose code is not public yet |
| `Scripts/common.py` | Functions that several scripts share (0.8.0) |
| `Scripts/build_env.py` | Build folders, number of jobs, and the check that no path of the build PC gets into a release |
| `Scripts/run_tests.py` | Builds the tests once, then runs several test programs at the same time (`BR_TEST_PROGRAMS`, default a quarter of the threads, 2 to 6), with low priority and a log. Tests in `timing_tests.txt` run alone afterwards. A failed test is tried again alone. `--in-turn` runs one program after another. Reports crashed and hanging tests |
| `Scripts/timing_tests.txt` | List of tests that must run alone |
| `Scripts/hand_test_checklist.py` | Page with the checklist for hand tests on 127.0.0.1 |
| `Scripts/virustotal_check.py` | Looks up the release files at VirusTotal. Uploads only with `--upload` |
| `Scripts/symbolize_crash.py` | Turns crash addresses into function names |
| `Scripts/sandbox_installer_test.py` | Tests Setup in Windows Sandbox |
| `Scripts/sandbox_sign_test.py` | Tests a signed Setup in Windows Sandbox |
| `Scripts/backup_gate.py` | Makes a backup with made-up data for a second PC (0.8.0) |
| `Scripts/build_codecs.sh` | Builds the image libraries in `native/` |
| `Scripts/ui_preview.py` | Builds only the window program and takes pictures of it with made-up data |
| `Scripts/i18n_catalog.py` | Finds, checks and merges translations |
| `Scripts/wiki.py` | Checks the user guide and its index (0.8.0) |
| `Scripts/meaning.py` | Vectors for the search by meaning in Settings, guide and the docs of the rule editor (0.8.0) |
| `Scripts/make_icons.py` | App and tray icons |
| `Scripts/demo_pages.py` | Made-up windows for the pictures in the README |
| `Scripts/readme_images.py` | Takes the pictures in the README |
| `Scripts/perf/br_soak.ps1` | Records processor and memory use over a long run |
| `Scripts/perf/capture_load.py` | Makes load on the screens for a capture test |
| `Scripts/mem/text_length_latency.py` | Time and memory of the search model for long texts |
| `Scripts/retrieval/run.sh` | Quality of the search with made-up screens |
| `Scripts/models/model_catalog.py` | Writes the list of model files with their hashes |
| `Scripts/models/prepare_all.py` | Makes all model files from their sources |
| `Scripts/models/stage_nsfw_046.py` | Prepares the filter model. `stage_ocr_variants.py` and `stage_ner.py` do the same for text recognition and names |
| `Scripts/nsfw/build_composites.py` | Data for the training of the filter model |
| `Scripts/nsfw/train_cnn.py` | Training and tests of the filter model |

## Features

These parts of the program exist for tests and development.

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Built-in self-tests | `rust/crates/br-agent/src/host/dev_self_test.rs`, `DevSelfTest::bench` | Tests of the codecs, the benchmark, replays and images without a full session. |
| Capture load self-test | `rust/crates/br-agent/src/host/capture_load_run.rs`, `CaptureLoadRun::run` | Artificial load on several screens. Measures the delay per capture step and drops. |
| Keyframe budget self-test | `rust/crates/br-agent/src/host/keyframe_budget_run.rs`, `KeyframeBudgetRun::run` | Measures the processor share and the text quality of image encoding against the limit. |

### Engines and devices

| Feature | Code entry point | Notes |
|---|---|---|
| Deterministic fake engine | `rust/crates/br-worker/src/engine/fake.rs`, `FakeEngine` | Test results instead of real ones (`inference.fake`, only with Developer Mode). |

### Shared security rules

| Feature | Code entry point | Notes |
|---|---|---|
| Developer Mode HKLM UAC gate | `rust/crates/br-contracts/src/developer.rs`, `active` | A release needs `developer.mode` and a mark that only an administrator prompt can write. See [Developer Mode](developer-mode.md). |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Developer.mode | `rust/crates/br-contracts/src/settings.rs`, `DeveloperSettings.mode` | See [Developer Mode](developer-mode.md). |
| Inference.fake | `rust/crates/br-contracts/src/settings.rs`, `InferenceSettings.fake` | Works only with Developer Mode. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Developer Mode UAC flow | `rust/crates/br-ui/src/views/about.rs`, `run_enable_developer_mode` | The steps to turn Developer Mode on and off. |

## Settings

See `developer.mode` and `inference.fake` in [settings](settings.md) and the page [Developer Mode](developer-mode.md).

## Known limits

- Drivers, accelerators and Windows Hello cannot be tested without real hardware. These parts are covered by hand checks.
- The build works on Windows x64 only.
- The release build by GitHub made 0.7.0-beta and 0.7.1-beta. SignPath is not connected yet. See [the pipeline](../procedures/ci-release-pipeline.md).
