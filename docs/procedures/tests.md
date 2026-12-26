# Tests

When a test is written, when it may be changed, and how the tests are run.

## What tests are for

A test stops an old fault from coming back. It is not there to show that new code is right.

- Write a test after a bug is fixed, or after you have seen in the running program that a behaviour is right. Not together with new code.
- After a bug fix, show that the test works: take the fix out, see the test fail, put the fix back.
- Some things can't be tested here, such as a real graphics card, a microphone, the tray or a real window. Don't write a fake test for them. Say in the pull request how you checked them, and add them to the hand checks.
- Tests never reach a real network address, never open the normal data folder and never open windows on the desktop.

## Every test says why it exists

The first line of a test names the fault and the fix. It is printed when the test fails.

```rust
let _why = br_testwhy::why!("<id or commit>: <what broke>; <what fixes it>");
```

The macro is in `rust/crates/br-testwhy`. The crate that uses it needs it as a development dependency.

## A test fails: what now

A failing test means the code is wrong. Fix the code. The test itself may be changed in three cases only:

| Case | What to do |
|---|---|
| The feature was changed on purpose, or a new feature affects it | Change the test after it failed, and say so in the commit |
| The PC was overloaded: the test fails in the full run and passes alone | Confirm it by running only that test. Then correct the timing, or add its name to `Scripts/timing_tests.txt` |
| The code is right, the test fails, and there is no visible reason | Write down why the test is wrong and ask the maintainer first |

Never delete a test, mark it `#[ignore]` or make its check weaker to get a green run.

## Prepare a new clone

You need the tools from the section "Build" in [README.md](../../README.md). The test programs also need native libraries, and two scripts use a drive that exists only on the maintainer's PC unless you set these variables. In PowerShell, from the root of the repository:

```powershell
$env:BR_TEST_TMP = "$PWD\artifacts\test-tmp"
$env:BR_TEST_LOG_DIR = "$PWD\artifacts\test-logs"
$env:BR_NATIVE_DIR = "$PWD\artifacts\test-native"
python Scripts/models/stage_genai_runtime.py
python Scripts/ci_release.py test-dlls --out "$env:BR_NATIVE_DIR"
```

The two scripts download pinned files (the first one about 254 MB) and check their hashes. This is once per clone; the variables are needed in every new terminal.

Write `BR_TEST_TMP` with backslashes. With forward slashes, four tests about folder links and paths fail although nothing is broken.

## Run them

| Command | What it does |
|---|---|
| `python Scripts/run_tests.py` | All tests, with a hidden console and low priority |
| `python Scripts/run_tests.py -p br-ui -p br-core` | Some crates |
| `python Scripts/run_tests.py -p br-ui -- motion` | Tests of one crate whose name contains "motion" |
| `python Scripts/run_tests.py --debug-info` | Line numbers in error output; slower |
| `python Scripts/run_tests.py --slot agent-1` | A second build folder, while another build runs. It is a separate folder only where the shared build cache exists; elsewhere set `CARGO_TARGET_DIR`. |
| `cargo clippy --workspace --all-targets -- -D warnings` | In `rust/`: warnings count as errors |
| `python -I -X utf8 Scripts/i18n_catalog.py check` | Translations complete |

What `run_tests.py` reports:

- Tests in `Scripts/timing_tests.txt` run at the end, one at a time.
- A failed test is run once more alone. If it passes then, it is listed as FLAKY and does not fail the run.
- CRASHED: a test program ended abnormally. HUNG: a run took longer than `BR_TEST_PASS_MINUTES` (90 minutes by default). Both fail the run.
- Exit code 0: all passed. 1: failures. 2: a crash, a time limit, or cargo itself failed.

## Tests with the real programs

The crate `br-conformance` starts the real agent and worker and talks to them over their pipes. It needs a built layout:

1. `python Scripts/dev_build.py` builds one into `artifacts/dev`. Another folder can be named in `BR_LAYOUT_DIR`.
2. `python Scripts/run_tests.py -p br-conformance`

Without a layout these tests skip themselves and count as passed. The summary then says `NOT RUN`. With `BR_REQUIRE_LAYOUT=1` they fail instead. After a change in the agent or the worker, build the layout again, or you test the old programs.

Tests of text recognition and name detection with the real models need a models folder in `BR_OCR_MODELS`. Without it they skip.

## Afterwards

End the programs that your test run left behind (cargo, test programs, test agents and workers), and only those. Left-over processes keep files open and use memory.
