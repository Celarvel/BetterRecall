# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Run the Rust test suite in the background: hidden console, low CPU priority, log to file.

Cargo started from a shell without a console (agent tools, IDE tasks) gives every test
binary and every console child its own console window, so the desktop flashes. Started
with CREATE_NO_WINDOW, cargo gets one hidden console that all children inherit.

    python Scripts/run_tests.py                      # whole workspace
    python Scripts/run_tests.py -p br-ui -p br-core  # some crates
    python Scripts/run_tests.py -p br-ui -- motion   # extra args go to cargo test
    python Scripts/run_tests.py --slot agent-1       # own build folder while another build runs
    python Scripts/run_tests.py --debug-info         # line numbers in backtraces, slower and bigger

Build folder, job count and incremental builds come from build_env.py.

Tests named in Scripts/timing_tests.txt are skipped in the main pass and run afterwards one at a
time, since they need exact timing. Failed tests are rerun alone once; a test that passes alone
is reported as FLAKY (congestion), not FAILED. Use --no-retry to turn that off.

The test in SLOW_TEST only sleeps for most of its minute, so it runs beside the main pass. A run of the
whole workspace also checks the scripts in SCRIPT_CHECKS with --self-test.

Prints a summary (passed, failed, flaky, failing test names) and the log path.
Exit 0 when every test passed, 1 on failures, 2 when cargo itself failed.
"""

import argparse
import concurrent.futures
import datetime
import io
import os
import re
import subprocess
import sys
import threading
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_env as shared_env  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "rust"
LOG_DIR = Path(r"K:\scratch\br-test-logs")

CREATE_NO_WINDOW = 0x08000000
BELOW_NORMAL_PRIORITY_CLASS = 0x00004000

RESULT_RE = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored")
FAILED_RE = re.compile(r"^test (\S+) \.\.\. FAILED$")
FAILED_LIST_RE = re.compile(r"^    (\S+)$")

SLOW_TEST = ("br-conformance", "agent_presence_guard", "weakening_setting_needs_fresh_presence_and_confirm_presence_lifts_it")
SCRIPT_CHECKS = ("models/model_catalog.py", "release_layout.py", "native_deps.py", "dev_build.py", "build_installer.py")


def build_env(slot: str = "dev", debug_info: bool = False) -> dict:
    env = shared_env.dev_env(dict(os.environ), slot, debug_info)
    env.setdefault("BR_TEST_TMP", r"K:\scratch\br-test-tmp")
    return env


TIMING_LIST = Path(__file__).resolve().parent / "timing_tests.txt"


def timing_tests() -> list[str]:
    if not TIMING_LIST.exists():
        return []
    out = []
    for line in TIMING_LIST.read_text(encoding="utf-8").splitlines():
        line = line.split("#", 1)[0].strip()
        if line:
            out.append(line)
    return out


def base_cmd(args) -> list[str]:
    cmd = ["cargo", "test", "--color", "never"]
    if args.package:
        for p in args.package:
            cmd += ["-p", p]
    else:
        cmd.append("--workspace")
    if not args.fail_fast:
        cmd.append("--no-fail-fast")
    return cmd


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("-p", "--package", action="append", default=[], help="crate to test (repeatable); default: whole workspace")
    ap.add_argument("--fail-fast", action="store_true", help="stop at the first failing test binary")
    ap.add_argument("--no-retry", action="store_true", help="do not rerun failed tests one at a time")
    ap.add_argument("--slot", choices=shared_env.SLOTS, default="dev", help="build folder, for builds at the same time")
    ap.add_argument("--debug-info", action="store_true", help="build with debug info")
    ap.add_argument("rest", nargs=argparse.REMAINDER, help="after --: arguments passed to cargo test")
    args = ap.parse_args()

    rest = args.rest[1:] if args.rest[:1] == ["--"] else args.rest
    filtered = any(not r.startswith("-") for r in rest)
    timing = [] if filtered else timing_tests()

    LOG_DIR.mkdir(parents=True, exist_ok=True)
    env = build_env(args.slot, args.debug_info)
    Path(env["BR_TEST_TMP"]).mkdir(parents=True, exist_ok=True)
    log_path = LOG_DIR / f"tests-{datetime.datetime.now():%Y%m%d-%H%M%S}.log"

    slow_crate, slow_binary, slow_name = SLOW_TEST
    slow = not filtered and (not args.package or slow_crate in args.package)
    passes = []
    main_rest = list(rest)
    for t in timing + [slow_name] * slow:
        main_rest += ["--skip", t]
    passes.append(("main", base_cmd(args) + (["--"] + main_rest if main_rest else [])))
    if timing:
        passes.append(("timing", base_cmd(args) + ["--"] + timing + ["--test-threads=1"]))

    passed = failed = ignored = 0
    failing: list[str] = []
    crashed: list[str] = []
    code = 0
    with open(log_path, "w", encoding="utf-8", errors="replace") as log, \
            concurrent.futures.ThreadPoolExecutor(2) as pool:
        slow_log = io.StringIO()
        slow_cmd = base_cmd(args) + ["--test", slow_binary, "--", *rest, slow_name, "--exact"]
        beside = [pool.submit(run_pass, slow_cmd, env, slow_log, "slow")] if slow else []
        in_turn = pool.submit(lambda: [run_pass(cmd, env, log, label) for label, cmd in passes])
        try:
            # Short waits: on Windows Ctrl+C does not interrupt a blocking read or wait.
            while concurrent.futures.wait([in_turn, *beside], timeout=0.3).not_done:
                pass
        except KeyboardInterrupt:
            stop_running()
            print(f"stopped; log: {log_path}")
            raise
        finally:
            concurrent.futures.wait([in_turn, *beside])
            log.write(slow_log.getvalue())
        done = in_turn.result() + [b.result() for b in beside]
        for p, f, i, names, ended, c in done:
            crashed += ended
            passed += p
            failed += f
            ignored += i
            failing += [n for n in names if n not in failing]
            if not names:
                code = code or c
        flaky: list[str] = []
        if failing and not args.no_retry and len(failing) <= 40:
            still: list[str] = []
            for name in failing:
                cmd = base_cmd(args) + ["--", name, "--exact", "--test-threads=1"]
                p, f, _, names, _, _ = run_pass(cmd, env, log, f"retry {name}")
                if p > 0 and f == 0 and not names:
                    flaky.append(name)
                else:
                    still.append(name)
            failed -= len(flaky)
            passed += len(flaky)
            failing = still
        if not args.package and not filtered:
            bad = script_checks(log)
            passed += len(SCRIPT_CHECKS) - len(bad)
            failed += len(bad)
            failing += bad

    print(f"passed {passed}, failed {max(failed, len(failing))}, ignored {ignored}")
    for name in flaky:
        print(f"FLAKY {name} (failed in the full run, passed alone)")
    for name in failing:
        print(f"FAILED {name}")
    for name in crashed:
        print(f"CRASHED {name}: the program ended early, its other tests did not run")
    print(f"log: {log_path}")
    if failing or crashed:
        return 1
    if code != 0:
        print(f"cargo exited with {code}; see the log")
        return 2
    return 0


RUNNING: list[subprocess.Popen] = []
STOPPED = threading.Event()


def stop_running() -> None:
    """Ends the cargo runs started here with their test programs: they have their own hidden console, so Ctrl+C misses them."""
    STOPPED.set()
    for proc in list(RUNNING):
        if proc.poll() is None and os.name == "nt":
            subprocess.run(["taskkill", "/T", "/F", "/PID", str(proc.pid)], capture_output=True, creationflags=CREATE_NO_WINDOW)
        elif proc.poll() is None:
            proc.kill()


def script_checks(log) -> list[str]:
    failing = []
    for name in SCRIPT_CHECKS:
        r = subprocess.run([sys.executable, str(ROOT / "Scripts" / name), "--self-test"], capture_output=True, text=True,
                           stdin=subprocess.DEVNULL, creationflags=CREATE_NO_WINDOW if os.name == "nt" else 0)
        log.write(f"== {name} --self-test: exit {r.returncode}\n{r.stdout}{r.stderr}")
        if r.returncode != 0:
            failing.append(f"Scripts/{name}")
    return failing


def run_pass(cmd: list[str], env: dict, log, label: str):
    flags = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS if os.name == "nt" else 0
    passed = failed = ignored = 0
    failing: list[str] = []
    crashed: list[str] = []
    in_failures_list = False
    if STOPPED.is_set():
        return 0, 0, 0, [], [], 1
    program = ""
    log.write(f"== {label}: " + " ".join(cmd) + "\n")
    log.flush()
    proc = subprocess.Popen(
        cmd,
        cwd=RUST,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        creationflags=flags,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    RUNNING.append(proc)
    if STOPPED.is_set():
        stop_running()
    assert proc.stdout is not None
    for line in proc.stdout:
        log.write(line)
        log.flush()
        s = line.rstrip("\r\n")
        if s.lstrip().startswith("Running "):
            program = s.split("(")[0].split("Running ", 1)[1].strip()
        elif s.startswith("note: test exited abnormally"):
            crashed.append(program)
        m = RESULT_RE.match(s)
        if m:
            passed += int(m.group(1))
            failed += int(m.group(2))
            ignored += int(m.group(3))
            in_failures_list = False
            continue
        m = FAILED_RE.match(s)
        if m and m.group(1) not in failing:
            failing.append(m.group(1))
            continue
        if s == "failures:":
            in_failures_list = True
            continue
        if in_failures_list:
            m = FAILED_LIST_RE.match(s)
            if m and m.group(1) not in failing:
                failing.append(m.group(1))
    code = proc.wait()
    return passed, failed, ignored, failing, crashed, code


if __name__ == "__main__":
    sys.exit(main())
