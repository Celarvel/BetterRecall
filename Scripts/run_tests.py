# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Run the Rust test suite in the background: hidden console, low CPU priority, log to file.

Cargo started from a shell without a console (agent tools, IDE tasks) gives every test
binary and every console child its own console window, so the desktop flashes. Started
with CREATE_NO_WINDOW, cargo gets one hidden console that all children inherit.

    python Scripts/run_tests.py                      # whole workspace
    python Scripts/run_tests.py -p br-ui -p br-core  # some crates
    python Scripts/run_tests.py -p br-ui -- motion   # extra args go to cargo test

Tests named in Scripts/timing_tests.txt are skipped in the main pass and run afterwards one at a
time, since they need exact timing. Failed tests are rerun alone once; a test that passes alone
is reported as FLAKY (congestion), not FAILED. Use --no-retry to turn that off.

Prints a summary (passed, failed, flaky, failing test names) and the log path.
Exit 0 when every test passed, 1 on failures, 2 when cargo itself failed.
"""

import argparse
import datetime
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "rust"
LOG_DIR = Path(os.environ.get("BR_TEST_LOG_DIR") or r"K:\scratch\br-test-logs")

CREATE_NO_WINDOW = 0x08000000
BELOW_NORMAL_PRIORITY_CLASS = 0x00004000

RESULT_RE = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored")
FAILED_RE = re.compile(r"^test (\S+) \.\.\. FAILED$")
FAILED_LIST_RE = re.compile(r"^    (\S+)$")


def build_env() -> dict:
    env = dict(os.environ)
    env.setdefault("CARGO_INCREMENTAL", "0")
    env.setdefault("CARGO_TARGET_DIR", r"J:\Agent\projects\br-046-target")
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
    ap.add_argument("rest", nargs=argparse.REMAINDER, help="after --: arguments passed to cargo test")
    args = ap.parse_args()

    rest = args.rest[1:] if args.rest[:1] == ["--"] else args.rest
    filtered = any(not r.startswith("-") for r in rest)
    timing = [] if filtered else timing_tests()

    LOG_DIR.mkdir(parents=True, exist_ok=True)
    Path(build_env()["BR_TEST_TMP"]).mkdir(parents=True, exist_ok=True)
    log_path = LOG_DIR / f"tests-{datetime.datetime.now():%Y%m%d-%H%M%S}.log"

    passes = []
    main_rest = list(rest)
    for t in timing:
        main_rest += ["--skip", t]
    passes.append(("main", base_cmd(args) + (["--"] + main_rest if main_rest else [])))
    if timing:
        passes.append(("timing", base_cmd(args) + ["--"] + timing + ["--test-threads=1"]))

    passed = failed = ignored = 0
    failing: list[str] = []
    code = 0
    with open(log_path, "w", encoding="utf-8", errors="replace") as log:
        for label, cmd in passes:
            p, f, i, names, c = run_pass(cmd, log, label)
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
                p, f, _, names, _ = run_pass(cmd, log, f"retry {name}")
                if p > 0 and f == 0 and not names:
                    flaky.append(name)
                else:
                    still.append(name)
            failed -= len(flaky)
            passed += len(flaky)
            failing = still

    print(f"passed {passed}, failed {max(failed, len(failing))}, ignored {ignored}")
    for name in flaky:
        print(f"FLAKY {name} (failed in the full run, passed alone)")
    for name in failing:
        print(f"FAILED {name}")
    print(f"log: {log_path}")
    if failing:
        return 1
    if code != 0:
        print(f"cargo exited with {code}; see the log")
        return 2
    return 0


def run_pass(cmd: list[str], log, label: str):
    flags = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS if os.name == "nt" else 0
    passed = failed = ignored = 0
    failing: list[str] = []
    in_failures_list = False
    log.write(f"== {label}: " + " ".join(cmd) + "\n")
    log.flush()
    start = os.path.getsize(log.name)
    with open(log.name, "ab") as out:
        proc = subprocess.Popen(
            cmd,
            cwd=RUST,
            env=build_env(),
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=subprocess.STDOUT,
            creationflags=flags,
        )
        code = proc.wait()
    with open(log.name, "rb") as f:
        f.seek(start)
        text = f.read().decode("utf-8", errors="replace")
    log.seek(0, os.SEEK_END)
    for line in text.splitlines():
        s = line.rstrip("\r\n")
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
    return passed, failed, ignored, failing, code


if __name__ == "__main__":
    sys.exit(main())
