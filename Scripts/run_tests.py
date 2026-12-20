# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Run the Rust test suite in the background: hidden console, low CPU priority, log to file.

Cargo started from a shell without a console (agent tools, IDE tasks) gives every test
binary and every console child its own console window, so the desktop flashes. Started
with CREATE_NO_WINDOW, cargo gets one hidden console that all children inherit.

    python Scripts/run_tests.py                      # whole workspace
    python Scripts/run_tests.py -p br-ui -p br-core  # some crates
    python Scripts/run_tests.py -p br-ui -- motion   # extra args go to cargo test

Prints a summary (passed, failed, failing test names) and the log path.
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
LOG_DIR = Path(r"K:\scratch\br-test-logs")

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


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("-p", "--package", action="append", default=[], help="crate to test (repeatable); default: whole workspace")
    ap.add_argument("--fail-fast", action="store_true", help="stop at the first failing test binary")
    ap.add_argument("rest", nargs=argparse.REMAINDER, help="after --: arguments passed to cargo test")
    args = ap.parse_args()

    cmd = ["cargo", "test", "--color", "never"]
    if args.package:
        for p in args.package:
            cmd += ["-p", p]
    else:
        cmd.append("--workspace")
    if not args.fail_fast:
        cmd.append("--no-fail-fast")
    rest = args.rest[1:] if args.rest[:1] == ["--"] else args.rest
    if rest:
        cmd += ["--"] + rest

    LOG_DIR.mkdir(parents=True, exist_ok=True)
    Path(build_env()["BR_TEST_TMP"]).mkdir(parents=True, exist_ok=True)
    log_path = LOG_DIR / f"tests-{datetime.datetime.now():%Y%m%d-%H%M%S}.log"

    flags = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS if os.name == "nt" else 0
    passed = failed = ignored = 0
    failing: list[str] = []
    in_failures_list = False
    with open(log_path, "w", encoding="utf-8", errors="replace") as log:
        log.write(" ".join(cmd) + "\n")
        proc = subprocess.Popen(
            cmd,
            cwd=RUST,
            env=build_env(),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            creationflags=flags,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        assert proc.stdout is not None
        for line in proc.stdout:
            log.write(line)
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
        code = proc.wait()

    print(f"passed {passed}, failed {failed}, ignored {ignored}")
    for name in failing:
        print(f"FAILED {name}")
    print(f"log: {log_path}")
    if failed or failing:
        return 1
    if code != 0:
        print(f"cargo exited with {code}; see the log")
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
