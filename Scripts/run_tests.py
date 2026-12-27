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
A test program that crashes is listed as CRASHED and always fails the run.
A pass (one cargo run) that takes longer than BR_TEST_PASS_MINUTES (default 90) is stopped with
everything it started, the tests that were still running are listed as HUNG, and the run fails.

The tests are built once. Then BR_TEST_PROGRAMS test programs (default: a quarter of the threads, 2 to 6) run at
the same time; the crates in ONE_AT_A_TIME share one place, and
the programs in SPLIT, whose tests wait for each other inside one process, run in several processes. --in-turn runs one program after another, as cargo does.

The test in SLOW_TEST only sleeps for most of its minute, so it runs beside the main pass. A run of the
whole workspace also checks the scripts in SCRIPT_CHECKS with --self-test.

The conformance tests (br-conformance) need a built layout (BR_LAYOUT_DIR or artifacts\\dev) and skip
themselves without one; the summary says how many did. BR_REQUIRE_LAYOUT=1 makes them fail instead.

Prints a summary (passed, failed, flaky, crashed, failing test names) and the log path.
Exit 0 when every test passed, 1 on failures, 2 when a test program crashed, a pass
was stopped at its time limit or cargo itself failed.
--self-test checks the parser of cargo's output.
"""

import argparse
import concurrent.futures
import datetime
import itertools
import json
import os
import re
import subprocess
import sys
import threading
import time
from dataclasses import dataclass, field, replace
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_env as shared_env  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "rust"
LOG_DIR = Path(os.environ.get("BR_TEST_LOG_DIR") or r"K:\scratch\br-test-logs")

CREATE_NO_WINDOW = 0x08000000
BELOW_NORMAL_PRIORITY_CLASS = 0x00004000

RESULT_RE = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored")
FAILED_RE = re.compile(r"^test (\S+) \.\.\. FAILED$")
FAILED_LIST_RE = re.compile(r"^    (\S+)$")
TARGET_RE = re.compile(r"^\s+(?:Running|Doc-tests) \S")
ANNOUNCED_RE = re.compile(r"^running \d+ tests?$")
TARGET_FAILED_RE = re.compile(r"error: [^`]* to rerun pass `(.+)`$")
NO_LAYOUT_RE = re.compile(r"br-conformance: skipped \S+: ")
SLOW_RE = re.compile(r"^test (\S+) .*has been running for over")
STARTED_RE = re.compile(r"^test (\S+) .*\.\.\. ?(\S*)")
BAD_EXIT_RE = re.compile(r"^  process didn't exit successfully: .*\((exit code: [^)]*)\)$")

SLOW_TEST = ("br-conformance", "agent_presence_guard", "weakening_setting_needs_fresh_presence_and_confirm_presence_lifts_it")
ONE_AT_A_TIME = ("br-conformance",)
SPLIT = {"-p br-agent --test gate_runtime_tests": 4}
SCRIPT_CHECKS = ("models/model_catalog.py", "release_layout.py", "native_deps.py", "dev_build.py", "build_installer.py",
                 "build_env.py", "run_tests.py", "ci_release.py", "ci_sign.py")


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
    cmd = ["cargo", "test", "--color", "never", *(["--release"] if args.release else [])]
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
    ap.add_argument("--release", action="store_true", help="release build of the tests")
    ap.add_argument("--fail-fast", action="store_true", help="stop at the first failing test binary")
    ap.add_argument("--no-retry", action="store_true", help="do not rerun failed tests one at a time")
    ap.add_argument("--self-test", action="store_true", help="check the output parser and exit")
    ap.add_argument("--slot", choices=shared_env.SLOTS, default="dev", help="build folder, for builds at the same time")
    ap.add_argument("--debug-info", action="store_true", help="build with debug info")
    ap.add_argument("--in-turn", action="store_true", help="one test program after another, started by cargo")
    ap.add_argument("rest", nargs=argparse.REMAINDER, help="after --: arguments passed to cargo test")
    args = ap.parse_args()
    if args.self_test:
        self_test()
        return 0

    rest = args.rest[1:] if args.rest[:1] == ["--"] else args.rest
    filtered = any(not r.startswith("-") for r in rest)
    timing = [] if filtered else timing_tests()

    LOG_DIR.mkdir(parents=True, exist_ok=True)
    env = build_env(args.slot, args.debug_info)
    Path(env["BR_TEST_TMP"]).mkdir(parents=True, exist_ok=True)
    for old in LOG_DIR.glob("part-*.log"):
        if time.time() - old.stat().st_mtime > pass_minutes() * 60:
            drop(old)
    log_path = LOG_DIR / f"tests-{datetime.datetime.now():%Y%m%d-%H%M%S}.log"

    plan = None
    if not args.in_turn and not args.release and all(x.startswith("--skip") or not x.startswith("-") for x in rest):
        with open(log_path, "w", encoding="utf-8", errors="replace") as log:
            plan = build_programs(args, env, log)
        if plan is None:
            print(f"cargo could not build the tests; see the log\nlog: {log_path}")
            return 2

    slow_crate, slow_binary, slow_name = SLOW_TEST
    slow = not filtered and (not args.package or slow_crate in args.package)
    passes = []
    main_rest = list(rest)
    for t in timing + [slow_name] * slow:
        main_rest += ["--skip", t]
    passes.append(("main", base_cmd(args) + (["--"] + main_rest if main_rest else [])))
    if timing:
        passes.append(("timing", base_cmd(args) + ["--"] + timing + ["--test-threads=1"]))

    passed = failed = ignored = no_layout = 0
    failing: list[str] = []
    crashed: list[str] = []
    hung: list[str] = []
    code = 0
    with open(log_path, "a", encoding="utf-8", errors="replace") as log, \
            concurrent.futures.ThreadPoolExecutor(2) as pool:
        slow_path = log_path.with_suffix(".slow.log")
        slow_cmd = base_cmd(args) + ["--test", slow_binary, "--", *rest, slow_name, "--exact"]
        beside = [pool.submit(run_beside, slow_cmd, env, slow_path, "slow")] if slow else []
        if plan is None:
            in_turn = pool.submit(run_in_turn, passes, env, log)
        else:
            in_turn = pool.submit(run_plan, plan, main_rest, timing, env, log)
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
            if slow_path.exists():
                log.write(slow_path.read_text(encoding="utf-8", errors="replace"))
                log.flush()
                try:
                    slow_path.unlink()
                except OSError:
                    pass
        for r in in_turn.result() + [b.result() for b in beside]:
            passed += r.passed
            failed += r.failed
            ignored += r.ignored
            no_layout += r.no_layout
            failing += [n for n in r.failing if n not in failing]
            crashed += r.crashed
            if r.crashed or not r.failing:
                code = code or r.code
            hung += r.hung
        flaky: list[str] = []
        if failing and not hung and not args.no_retry and len(failing) <= 40:
            still: list[str] = []
            for i, name in enumerate(failing):
                alone = [name, "--exact", "--test-threads=1"]
                if plan is None:
                    r = run_pass(base_cmd(args) + ["--", *alone], env, log, f"retry {name}")
                else:
                    r = run_programs(plan, alone, env, log, f"retry {name}", 1)
                if r.hung:
                    hung = r.hung
                    still += failing[i:]
                    break
                if r.passed > 0 and r.failed == 0 and r.code == 0:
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
    if no_layout:
        print(f"NOT RUN {no_layout} conformance tests counted as passed: no built layout (BR_LAYOUT_DIR)")
    for name in flaky:
        print(f"FLAKY {name} (failed in the full run, passed alone)")
    for name in failing:
        print(f"FAILED {name}")
    for target in crashed:
        print(f"CRASHED {target}: the program ended early, its other tests did not run")
    for name in hung:
        print(f"HUNG {name}")
    print(f"log: {log_path}")
    if hung:
        print(f"stopped after {pass_minutes():g} minutes (BR_TEST_PASS_MINUTES); the remaining tests did not run")
        return 2
    if failing:
        return 1
    if code != 0:
        print(f"cargo exited with {code}; see the log")
        return 2
    return 0


@dataclass
class Pass:
    passed: int = 0
    failed: int = 0
    ignored: int = 0
    no_layout: int = 0
    failing: list[str] = field(default_factory=list)
    crashed: list[str] = field(default_factory=list)
    silent: list[str] = field(default_factory=list)
    hung: list[str] = field(default_factory=list)
    code: int = 0


def pass_minutes() -> float:
    return float(os.environ.get("BR_TEST_PASS_MINUTES") or 90)


def kill_tree(proc: subprocess.Popen) -> None:
    if os.name == "nt":
        subprocess.run(["taskkill", "/F", "/T", "/PID", str(proc.pid)], capture_output=True, creationflags=CREATE_NO_WINDOW)
    proc.kill()
    proc.wait()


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


def run_in_turn(passes: list, env: dict, log) -> list[Pass]:
    done = []
    for label, cmd in passes:
        done.append(run_pass(cmd, env, log, label))
        if done[-1].hung:
            break
    return done


@dataclass
class Program:
    package: str
    folder: Path
    title: str
    rerun: str
    exe: str
    env: dict
    only: list[str] | None = None
    part: str = ""


@dataclass
class Plan:
    programs: list[Program]
    doc_cmd: list[str] | None


def build_programs(args, env: dict, log) -> Plan | None:
    """Builds the tests and lists the test programs with the environment that cargo gives them."""
    cmd = base_cmd(args) + ["--no-run", "--message-format=json-render-diagnostics"]
    log.write("== build: " + " ".join(cmd) + "\n")
    log.flush()
    flags = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS if os.name == "nt" else 0
    began = time.monotonic()
    with open(log.name, "ab") as out:
        proc = subprocess.Popen(cmd, cwd=RUST, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=out, creationflags=flags)
        RUNNING.append(proc)
        text = proc.communicate()[0].decode("utf-8", errors="replace")
    if proc.returncode != 0:
        return None
    print(f"built in {time.monotonic() - began:.0f} s", flush=True)
    meta = json.loads(subprocess.run(["cargo", "metadata", "--no-deps", "--format-version=1"], cwd=RUST, env=env,
                                     capture_output=True, stdin=subprocess.DEVNULL, creationflags=flags).stdout)
    packages = {p["id"]: p for p in meta["packages"]}
    target = Path(env["CARGO_TARGET_DIR"])
    libs: list[str] = []
    programs, has_docs = [], False
    for line in text.splitlines():
        if not line.startswith("{"):
            continue
        m = json.loads(line)
        if m.get("reason") == "build-script-executed":
            for path in m.get("linked_paths", []):
                path = path.split("=", 1)[-1]
                if Path(path).is_relative_to(target) and path not in libs:
                    libs.append(path)
        if m.get("reason") != "compiler-artifact" or m["package_id"] not in packages:
            continue
        pkg, t = packages[m["package_id"]], m["target"]
        has_docs |= bool(t.get("doctest")) and "lib" in t["kind"]
        if not m.get("executable") or not m["profile"]["test"]:
            continue
        folder = Path(pkg["manifest_path"]).parent
        src = Path(t["src_path"])
        shown = src.relative_to(folder) if src.is_relative_to(folder) else src
        kind = t["kind"][0]
        rerun = f"-p {pkg['name']} " + ("--lib" if kind in ("lib", "rlib") else f"--{kind} {t['name']}")
        own = {"CARGO_MANIFEST_DIR": str(folder), "CARGO_PKG_NAME": pkg["name"], "CARGO_PKG_VERSION": pkg["version"]}
        title = f"{'' if kind == 'test' else 'unittests '}{shown} ({m['executable']})"
        programs.append(Program(pkg["name"], folder, title, rerun, m["executable"], own))
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], cwd=RUST, env=env, capture_output=True, text=True,
                             stdin=subprocess.DEVNULL, creationflags=flags).stdout.strip()
    path = os.pathsep.join([*libs, str(target / "debug" / "deps"), str(target / "debug"), str(Path(sysroot) / "bin"), env.get("PATH", "")])
    for p in programs:
        p.env["PATH"] = path
    return Plan(programs, base_cmd(args) + ["--doc"] if has_docs else None)


def programs_at_once() -> int:
    v = os.environ.get("BR_TEST_PROGRAMS", "").strip()
    return int(v) if v.isdigit() and int(v) > 0 else min(6, max(2, (os.cpu_count() or 4) // 4))


def run_plan(plan: Plan, rest: list[str], timing: list[str], env: dict, log) -> list[Pass]:
    done = [run_programs(plan, rest, env, log, "main", programs_at_once(), docs=True)]
    if timing and not done[0].hung:
        done.append(run_programs(plan, timing + ["--test-threads=1"], env, log, "timing", 1))
    return done


def run_programs(plan: Plan, rest: list[str], env: dict, log, label: str, at_once: int, docs: bool = False) -> Pass:
    log.write(f"== {label}: {len(plan.programs)} programs, {at_once} at once, " + " ".join(rest) + "\n")
    log.flush()
    ends = time.monotonic() + pass_minutes() * 60
    lock, total = threading.Lock(), Pass()
    programs = [part for p in plan.programs for part in (split(p, rest, env) if at_once > 1 and p.rerun in SPLIT else [p])]

    def run(p: Program) -> None:
        keep(*run_program(p, rest, env, max(1.0, ends - time.monotonic())))

    def doc() -> None:
        part = Path(log.name).with_suffix(".doc.log")
        r = run_beside(plan.doc_cmd + (["--", *rest] if rest else []), env, part, "doc")
        text = part.read_text(encoding="utf-8", errors="replace")
        drop(part)
        if "no library targets found" in text:
            return
        keep(text, r)

    def keep(text: str, r: Pass) -> None:
        with lock:
            log.write(text)
            log.flush()
            for name in ("passed", "failed", "ignored", "no_layout"):
                setattr(total, name, getattr(total, name) + getattr(r, name))
            total.failing += [n for n in r.failing if n not in total.failing]
            total.crashed += r.crashed
            total.hung += r.hung
            total.code = total.code or r.code

    # The programs that took longest last time start first, so none is left over at the end.
    times = read_times()
    ordered = sorted(programs, key=lambda p: -times.get(p.rerun + p.part, 5.0))
    with concurrent.futures.ThreadPoolExecutor(at_once) as pool:
        jobs = []
        shared = [p for p in ordered if p.package in ONE_AT_A_TIME]
        if shared:
            jobs.append(pool.submit(lambda: [run(p) for p in shared]))
        if docs and plan.doc_cmd:
            jobs.append(pool.submit(doc))
        jobs += [pool.submit(run, p) for p in ordered if p.package not in ONE_AT_A_TIME]
        for j in jobs:
            j.result()
    if label == "main":
        write_times(times)
    return total


def split(p: Program, rest: list[str], env: dict) -> list[Program]:
    """The same program several times, each with its share of the tests. All tests if the list cannot be read."""
    flags = CREATE_NO_WINDOW if os.name == "nt" else 0
    r = subprocess.run([p.exe, *rest, "--list", "--format=terse"], cwd=p.folder, env={**env, **p.env}, capture_output=True,
                       text=True, stdin=subprocess.DEVNULL, creationflags=flags)
    names = [line[:-6] for line in r.stdout.splitlines() if line.endswith(": test")]
    n = min(SPLIT[p.rerun], len(names))
    if r.returncode != 0 or n < 2:
        return [p]
    return [replace(p, only=names[i::n], part=f" {i + 1}/{n}") for i in range(n)]


PART = itertools.count(1)


def drop(path: Path) -> None:
    """A leftover child of a test can hold the file; the next run removes it."""
    try:
        path.unlink(missing_ok=True)
    except OSError:
        pass


TIMES: dict[str, float] = {}
TIMES_FILE = LOG_DIR / "program-times.json"


def read_times() -> dict[str, float]:
    try:
        return {str(k): float(v) for k, v in json.loads(TIMES_FILE.read_text(encoding="utf-8")).items()}
    except (OSError, ValueError, AttributeError):
        return {}


def write_times(old: dict[str, float]) -> None:
    try:
        TIMES_FILE.write_text(json.dumps({**old, **TIMES}, indent=1), encoding="utf-8")
    except OSError:
        pass


def run_program(p: Program, rest: list[str], env: dict, limit: float) -> tuple[str, Pass]:
    if STOPPED.is_set():
        return "", Pass(code=1)
    flags = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS if os.name == "nt" else 0
    part = LOG_DIR / f"part-{os.getpid()}-{next(PART)}.log"
    began = time.monotonic()
    with open(part, "wb") as out:
        args = rest if p.only is None else [*p.only, "--exact"]
        proc = subprocess.Popen([p.exe, *args], cwd=p.folder, env={**env, **p.env}, stdin=subprocess.DEVNULL,
                                stdout=out, stderr=subprocess.STDOUT, creationflags=flags)
        RUNNING.append(proc)
        if STOPPED.is_set():
            stop_running()
        try:
            code, timed_out = proc.wait(timeout=limit), False
        except subprocess.TimeoutExpired:
            kill_tree(proc)
            code, timed_out = 1, True
    TIMES[p.rerun + p.part] = round(time.monotonic() - began, 1)
    text = f"     Running {p.title}{p.part}\n" + part.read_text(encoding="utf-8", errors="replace")
    drop(part)
    if code != 0 and not timed_out:
        text += f"\nerror: test failed, to rerun pass `{p.rerun}`\n"
        if code != 101:
            text += f"\nCaused by:\n  process didn't exit successfully: `{p.exe}` (exit code: 0x{code & 0xffffffff:x})\n"
    r = parse_output(text)
    r.code = code
    if timed_out:
        r.hung = still_running(text)
    elif r.silent:
        r.crashed += r.silent
        r.code = code or 1
    return text, r


def run_beside(cmd: list[str], env: dict, path: Path, label: str) -> Pass:
    with open(path, "w", encoding="utf-8", errors="replace") as log:
        return run_pass(cmd, env, log, label)


def run_pass(cmd: list[str], env: dict, log, label: str) -> Pass:
    flags = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS if os.name == "nt" else 0
    if STOPPED.is_set():
        return Pass(code=1)
    log.write(f"== {label}: " + " ".join(cmd) + "\n")
    log.flush()
    start = os.path.getsize(log.name)
    limit = pass_minutes() * 60
    with open(log.name, "ab") as out:
        proc = subprocess.Popen(
            cmd,
            cwd=RUST,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=subprocess.STDOUT,
            creationflags=flags,
        )
        RUNNING.append(proc)
        if STOPPED.is_set():
            stop_running()
        try:
            code = proc.wait(timeout=limit)
            timed_out = False
        except subprocess.TimeoutExpired:
            kill_tree(proc)
            code, timed_out = 1, True
    with open(log.name, "rb") as f:
        f.seek(start)
        text = f.read().decode("utf-8", errors="replace")
    log.seek(0, os.SEEK_END)
    r = parse_output(text)
    r.code = code
    if timed_out:
        r.hung = still_running(text)
    elif r.silent:
        r.crashed += r.silent
        r.code = code or 1
    return r


def still_running(text: str) -> list[str]:
    target = "cargo (no test program was running)"
    last = ""
    slow: list[str] = []
    for s in text.splitlines():
        if TARGET_RE.match(s):
            target, last, slow = s.strip(), "", []
            continue
        m = SLOW_RE.match(s)
        if m:
            slow.append(m.group(1))
            continue
        m = STARTED_RE.match(s)
        if m:
            last = f"last finished test: {m.group(1)}"
            if m.group(1) in slow:
                slow.remove(m.group(1))
            if not m.group(2):
                slow.append(m.group(1))
    return [f"{name} in {target}" for name in slow] or [f"{target} {last}".strip()]


def parse_output(text: str) -> Pass:
    r = Pass(no_layout=len(NO_LAYOUT_RE.findall(text)))
    in_failures_list = has_result = False
    named: set[str] = set()
    target = program = ""
    announced = False

    def close() -> None:
        if announced and not has_result and not target:
            r.silent.append(program)

    def add(name: str) -> None:
        named.add(name)
        if name not in r.failing:
            r.failing.append(name)

    for s in text.splitlines():
        if TARGET_RE.match(s):
            close()
            in_failures_list = has_result = announced = False
            program = s.strip()
            named.clear()
            target = ""
            continue
        if ANNOUNCED_RE.match(s):
            announced = True
            continue
        m = RESULT_RE.match(s)
        if m:
            r.passed += int(m.group(1))
            r.failed += int(m.group(2))
            r.ignored += int(m.group(3))
            in_failures_list = False
            has_result = True
            continue
        m = TARGET_FAILED_RE.search(s)
        if m:
            target = m.group(1)
            if not (has_result and named):
                r.crashed.append(target)
            continue
        m = BAD_EXIT_RE.match(s)
        if m and target:
            if target in r.crashed:
                r.crashed.remove(target)
            r.crashed.append(f"{target} ({m.group(1)})")
            continue
        m = FAILED_RE.match(s)
        if m:
            add(m.group(1))
            continue
        if s == "failures:":
            in_failures_list = True
            continue
        if in_failures_list:
            m = FAILED_LIST_RE.match(s)
            if m:
                add(m.group(1))
    close()
    return r


def self_test() -> None:
    flaky = """
     Running tests\\host_tests.rs (target\\debug\\deps\\host_tests-1.exe)

running 2 tests
test one ... ok
test two ... FAILED

failures:
    two

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s

error: test failed, to rerun pass `-p br-agent --test host_tests`
"""
    crash = """
     Running tests\\engine_tests.rs (target\\debug\\deps\\engine_tests-1.exe)

running 9 tests
test three ... ok
error: test failed, to rerun pass `-p br-worker --test engine_tests`

Caused by:
  process didn't exit successfully: `target\\debug\\deps\\engine_tests-1.exe --skip a (b)` (exit code: 0xc0000005, STATUS_ACCESS_VIOLATION)
note: test exited abnormally; to see the full output pass --no-capture to the harness.
"""
    tail = """
error: 2 targets failed:
    `-p br-agent --test host_tests`
    `-p br-worker --test engine_tests`
"""
    want = "-p br-worker --test engine_tests (exit code: 0xc0000005, STATUS_ACCESS_VIOLATION)"
    r = parse_output(flaky + tail)
    assert (r.passed, r.failed, r.failing, r.crashed) == (1, 1, ["two"], []), r
    for text in (flaky + crash + tail, crash + flaky + tail):
        r = parse_output(text)
        assert r.failing == ["two"] and r.crashed == [want], \
            f"s20 C3: a crash next to a failed test was lost: {r}"
    one_thread = crash.replace("three ... ok\nerror:", "three ... error:")
    assert one_thread != crash
    r = parse_output(flaky + one_thread + tail)
    assert r.failing == ["two"] and r.crashed == [want], \
        f"s20 C3: with --test-threads=1 cargo's error follows the test name on one line; the crash was lost: {r}"
    silent = flaky.replace("test two ... FAILED", "").split("failures:")[0] + flaky.split("0.10s")[1]
    assert parse_output(silent).crashed == ["-p br-agent --test host_tests"], \
        "s20 C3: a program that ends without a result line counts as crashed"
    quiet = silent.split("error: test failed")[0]
    named = ["Running tests\\host_tests.rs (target\\debug\\deps\\host_tests-1.exe)"]
    for text in (quiet, quiet + flaky):
        assert parse_output(text).silent == named, \
            "40fd29a2: a program that ends with exit code 0 and no result line hid its other tests"
    assert parse_output(silent).silent == [] and parse_output(flaky + crash).silent == []
    late = flaky + crash.split("engine_tests`\n", 1)[1]
    assert parse_output(late).crashed == [want.replace("br-worker --test engine", "br-agent --test host")], \
        "s20 C3: a crash after the summary line counts as crashed"
    skips = "br-conformance: skipped a_b: no built layout\ntest a_b ... br-conformance: skipped main: no built layout\nok\n"
    assert parse_output(skips).no_layout == 2, "s20 D39: conformance tests without a layout are counted"
    head = "     Running tests\\a.rs (a-1.exe)\n\nrunning 3 tests\n"
    where = " in Running tests\\a.rs (a-1.exe)"
    many = head + "test x has been running for over 60 seconds\ntest y has been running for over 60 seconds\ntest x ... ok\n"
    assert still_running(many) == ["y" + where], still_running(many)
    assert still_running(head + "test x ... ok\ntest z ... ") == ["z" + where], "s20 C6: the hung test is named"
    assert still_running(head + "test x ... ok\n")[0].endswith("last finished test: x")
    print("run_tests self-test ok")


if __name__ == "__main__":
    sys.exit(main())
