# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""The CI release build on this PC, for a security fix that must not reach GitHub yet (docs\procedures\release-procedure.md, section 7).

  python Scripts/ci_local.py build [--reason TEXT] [--work DIR]
  python Scripts/ci_local.py build --run DIR
  python Scripts/ci_local.py sign --run DIR [--vault DIR] (--signed-layout ZIP [--signed-installer EXE] | --no-authenticode)
  python Scripts/ci_local.py build --test [--skip-checks] / sign --run DIR --vault <test vault> --no-authenticode
  python Scripts/ci_local.py --self-test

build  copies the committed HEAD into a folder of its own that has no link to GitHub, and runs the steps of
       release-build.yml there in the same order: native DLLs, texts, user guide, clippy, all tests, release
       layout, conformance tests. A step that fails stops the build; `build --run DIR` goes on from that step.
       A release needs every step, a commit that is not on GitHub and a changelog with critical fixes only.
sign   does what ci_sign.py and release-pack.yml do: seals the layout, signs integrity.json, packs the
       installer, signs update.json and emergency.json (class security) and checks everything again.
       SignPath signs two times. Send it signpath\layout.zip from the run folder and give the answer with
       --signed-layout; the script then stops with the packed installer, which goes to SignPath too, and goes
       on with --signed-installer. A signed file may differ from the built one only in its signature.
       --no-authenticode leaves both out; the release text must say so.

Nothing here pushes, starts a workflow or calls gh. The network is used for reading only: crates, pinned
packages, the public trust files and the list of published releases. The passphrase is asked for in the
terminal and goes to br-sign only.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import shutil
import subprocess
import sys
import time
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REASON = "Fixes a critical security problem"
MIN_FREE_GB = 25
PASS_ENV = "BR_SIGN_PASSPHRASE"
PY = [sys.executable, "-X", "utf8"]


def git(*args: str, cwd: Path = ROOT) -> str:
    r = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, encoding="utf-8")
    if r.returncode != 0:
        raise SystemExit(f"ci_local: git {args[0]} failed: {r.stderr.strip()}")
    return r.stdout.strip()


def on_github(commit: str) -> list[str]:
    return [b.strip() for b in git("branch", "-r", "--contains", commit).splitlines() if b.strip()]


def require_unpublished(commit: str) -> None:
    where = on_github(commit)
    if where:
        raise SystemExit(f"ci_local: {commit[:12]} is already on GitHub ({', '.join(where)}); this route is for fixes that "
                         "are not. Use `python Scripts/ci_sign.py release`")


class Run:
    def __init__(self, folder: Path):
        self.dir = folder.resolve()
        self.src, self.out, self.logs = self.dir / "src", self.dir / "out", self.dir / "logs"
        self.file = self.dir / "state.json"
        self.state = json.loads(self.file.read_text(encoding="utf-8")) if self.file.is_file() else {}

    def save(self, **values) -> None:
        self.state.update(values)
        tmp = self.file.with_suffix(".tmp")
        tmp.write_text(json.dumps(self.state, indent=1) + "\n", encoding="utf-8")
        tmp.replace(self.file)

    def use_scripts(self) -> None:
        sys.path.insert(0, str(self.src / "Scripts"))

    def check_source(self) -> None:
        if git("rev-parse", "HEAD", cwd=self.src) != self.state["commit"] or git("status", "--porcelain", cwd=self.src):
            raise SystemExit(f"ci_local: {self.src} was changed after the checkout; start a new build")
        if git("remote", cwd=self.src):
            raise SystemExit(f"ci_local: {self.src} has a remote; start a new build")


def base_env() -> dict[str, str]:
    drop = {PASS_ENV, "GH_TOKEN", "GITHUB_TOKEN", "RUSTC_WRAPPER", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"}
    env = {k: v for k, v in os.environ.items() if k not in drop}
    env.update(CARGO_INCREMENTAL="0", CARGO_TERM_COLOR="never", PYTHONUTF8="1")
    return env


def steps(r: Run) -> list[tuple[str, list[str], str, dict[str, str]]]:
    """(name, command, folder inside the checkout, extra environment), as in release-build.yml."""
    d, kind = r.dir, r.state["kind"]
    release_target = {"CARGO_TARGET_DIR": str(d / "target-release")}
    check = {"CARGO_TARGET_DIR": r.state["checksTarget"], "CARGO_PROFILE_DEV_DEBUG": "0", "CARGO_PROFILE_TEST_DEBUG": "0",
             "BR_TEST_TMP": str(d / "test-tmp"), "BR_TEST_LOG_DIR": str(d / "test-logs"), "BR_NATIVE_DIR": str(d / "native")}
    conformance = {**release_target, "BR_LAYOUT_DIR": str(d / "conformance-layout"), "BR_REQUIRE_LAYOUT": "1",
                   "BR_TEST_TMP": str(d / "test-tmp"), "BR_TEST_LOG_DIR": str(d / "test-logs-conformance"),
                   "BR_TEST_PASS_MINUTES": "15"}
    flags = [*PY, "Scripts/ci_release.py", "release-flags", "--", "python"]
    genai = ("genai-runtime", [*PY, "Scripts/models/stage_genai_runtime.py", "--cache", str(d / "genai-cache")], ".", {})
    checks = [
        ("test-dlls", [*PY, "Scripts/ci_release.py", "test-dlls", "--out", str(d / "native")], ".", {}),
        ("i18n-app", [*PY, "Scripts/i18n_catalog.py", "check"], ".", {}),
        ("i18n-setup", [*PY, "Scripts/i18n_catalog.py", "setup-check"], ".", {}),
        ("i18n-agent", [*PY, "Scripts/i18n_catalog.py", "agent-check"], ".", {}),
        ("user-guide", [*PY, "Scripts/wiki.py", "check"], ".", {}),
        ("clippy", ["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"], "rust", check),
        ("tests", [*PY, "Scripts/run_tests.py"], ".", check),
    ]
    build = [
        ("trust", [*PY, "Scripts/ci_release.py", "trust", "--kind", kind, "--out", str(d / "trust")], ".", {}),
        ("layout", [*PY, "Scripts/build_installer.py", "--trust", str(d / "trust" / "trust-pq"), "--ci-stage", "layout",
                    "--out", str(r.out)], ".", release_target),
        ("conformance-layout", [*flags, "Scripts/dev_build.py", "--only", "Agent,Cli,Mcp,Worker", "--out",
                                str(d / "conformance-layout")], ".", release_target),
        ("conformance", [*flags, "Scripts/run_tests.py", "--release", "-p", "br-conformance"], ".", conformance),
    ]
    return [genai, *([] if r.state["skipChecks"] else checks), *build]


def run_step(r: Run, number: int, step: tuple[str, list[str], str, dict[str, str]]) -> None:
    name, cmd, folder, extra = step
    r.logs.mkdir(exist_ok=True)
    for key in ("BR_TEST_TMP", "BR_TEST_LOG_DIR"):
        if key in extra:
            Path(extra[key]).mkdir(parents=True, exist_ok=True)
    log = r.logs / f"{number:02}-{name}.log"
    print(f"{dt.datetime.now():%H:%M:%S} {name} ...", flush=True)
    started = time.monotonic()
    with open(log, "wb") as f:
        code = subprocess.run(cmd, cwd=r.src / folder, env={**base_env(), **extra}, stdout=f, stderr=subprocess.STDOUT,
                              stdin=subprocess.DEVNULL).returncode
    took = round(time.monotonic() - started)
    if code != 0:
        tail = log.read_text(encoding="utf-8", errors="replace").splitlines()[-25:]
        print("\n".join(tail))
        raise SystemExit(f"ci_local: step {name} failed ({code}) after {took} s; log: {log}\n"
                         f"After a repair of this PC: python Scripts/ci_local.py build --run \"{r.dir}\"\n"
                         f"After a change of the code: commit it and start a new build")
    print(f"{dt.datetime.now():%H:%M:%S} {name} ok, {took} s", flush=True)
    r.save(done=[*r.state.get("done", []), name], seconds={**r.state.get("seconds", {}), name: took})


def new_run(a: argparse.Namespace) -> Run:
    kind = "test" if a.test else "release"
    if a.skip_checks and not a.test:
        raise SystemExit("ci_local: a release needs every check; --skip-checks is for --test only")
    if git("status", "--porcelain", "--untracked-files=no"):
        raise SystemExit("ci_local: there are changes that are not committed; commit them on a local branch first")
    commit = git("rev-parse", "HEAD")
    if kind == "release":
        require_unpublished(commit)
    base = Path(a.work).resolve() if a.work else ROOT / "artifacts" / "ci-local"
    base.mkdir(parents=True, exist_ok=True)
    free = shutil.disk_usage(base).free / 1e9
    if free < a.min_free:
        raise SystemExit(f"ci_local: {free:.0f} GB free at {base}, a run needs about {a.min_free}; use --work")
    run_id = f"{dt.datetime.now():%Y%m%d%H%M%S}"
    r = Run(base / run_id)
    r.dir.mkdir()
    git("clone", "--quiet", "--no-checkout", "--shared", str(ROOT), str(r.src))
    git("remote", "remove", "origin", cwd=r.src)
    git("checkout", "--quiet", "--detach", commit, cwd=r.src)
    r.use_scripts()
    import ci_release
    version = ci_release.read_version()
    checks_target = os.environ.get("CARGO_TARGET_DIR") or str(r.dir / "target-checks")
    r.save(format=1, kind=kind, version=version, commit=commit, runId=run_id, reason=a.reason, skipChecks=a.skip_checks,
           checksTarget=checks_target, done=[])
    return r


def security_mark(r: Run) -> dict:
    import release_emergency as em
    version, reason = r.state["version"], r.state["reason"]
    if r.state["kind"] == "release":
        def no_tool() -> Path:
            raise SystemExit("ci_local: a new mark does not need br-sign")
        return em.planned(version, True, "security", reason, no_tool)
    problem = em.reason_problem(reason)
    if problem:
        raise SystemExit(f"ci_local: {problem}")
    return {"class": "security", "reason": reason, "emergencySince": version}


def cmd_build(a: argparse.Namespace) -> None:
    if a.run:
        r = Run(Path(a.run))
        if not r.state:
            raise SystemExit(f"ci_local: {r.dir} is not a run folder")
        r.use_scripts()
    else:
        r = new_run(a)
    r.check_source()
    if r.state["kind"] == "release":
        require_unpublished(r.state["commit"])
    security_mark(r)
    print(f"run folder {r.dir}\nversion {r.state['version']}, commit {r.state['commit']}, {r.state['kind'].upper()} trust chain")
    for number, step in enumerate(steps(r), 1):
        if step[0] not in r.state["done"]:
            run_step(r, number, step)
    r.check_source()
    pack_for_signpath(r)
    print(f"build done. Files for SignPath: {r.dir / 'signpath' / 'layout.zip'}\n"
          f"next: python Scripts/ci_local.py sign --run \"{r.dir}\" --signed-layout <zip from SignPath>")


def pack_for_signpath(r: Run) -> None:
    dest = r.dir / "signpath" / "layout.zip"
    if dest.is_file():
        return
    import ci_release
    dest.parent.mkdir(exist_ok=True)
    tmp = dest.with_suffix(".tmp")
    with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED) as z:
        for rel in ci_release.OWN_BINARIES:
            z.write(r.out / "layout" / rel, rel)
    tmp.replace(dest)


def without_signature(data: bytes) -> bytes | None:
    """The PE file as it was before it was signed: no CheckSum, no certificate entry, no certificate table at the end."""
    import build_installer as bi
    found = bi.pe_checksum_and_security_dir(data)
    if found is None:
        return None
    _, at, size = found
    if at and (size == 0 or at + size != len(data)):
        return None
    opt = int.from_bytes(data[0x3C:0x40], "little") + 24
    entry = opt + (96 if int.from_bytes(data[opt:opt + 2], "little") == 0x10B else 112) + 32
    body = bytearray(data[:at] if at else data)
    body[opt + 64:opt + 68] = bytes(4)
    body[entry:entry + 8] = bytes(8)
    return bytes(body)


def signature_problem(built: bytes, signed: bytes) -> str | None:
    want, got = without_signature(built), without_signature(signed)
    if want is None or got is None:
        return "is not a PE file with one signature at its end"
    pad = len(got) - len(want)
    if not 0 <= pad < 8 or got != want + bytes(pad):
        return "differs from the built file in more than its signature"
    return None


def take_signed_layout(r: Run, source: Path) -> None:
    import ci_release
    layout, signed = r.out / "layout", {}
    with zipfile.ZipFile(source) as z:
        for rel in ci_release.OWN_BINARIES:
            try:
                signed[rel] = z.read(rel)
            except KeyError:
                raise SystemExit(f"ci_local: {source} has no {rel}") from None
    with zipfile.ZipFile(r.dir / "signpath" / "layout.zip") as z:
        problems = [f"{rel} {why}" for rel, data in signed.items() if (why := signature_problem(z.read(rel), data))]
    if problems:
        raise SystemExit("ci_local: " + "\n  ".join(problems))
    for rel, data in signed.items():
        (layout / rel).write_bytes(data)
    ci_release.require_authenticode([layout / rel for rel in ci_release.OWN_BINARIES])


def confirm_public_texts(r: Run, mark: dict, ask=None) -> None:
    import release_emergency as em
    if r.state["kind"] != "release":
        return
    print("Everybody can read these texts before the code is public. They must not say where the hole is.\n"
          f"--- reason shown to users\n{mark['reason']}\n--- changelog\n{em.changelog_of(r.state['version'])}\n---", flush=True)
    if ask is None and not sys.stdin.isatty():
        raise SystemExit("ci_local: these texts need your yes in a terminal; nothing was signed")
    if (ask or input)(f"Type {r.state['version']} if they give nothing away: ").strip() != r.state["version"]:
        raise SystemExit("ci_local: not confirmed; nothing was signed")


def ci_release_step(r: Run, *args: str) -> None:
    if subprocess.run([*PY, "Scripts/ci_release.py", *args], cwd=r.src, env=base_env()).returncode != 0:
        raise SystemExit(f"ci_local: ci_release {args[0]} failed")


def cmd_sign(a: argparse.Namespace) -> None:
    r = Run(Path(a.run))
    missing = [s[0] for s in steps(r) if s[0] not in r.state.get("done", [])] if r.state else ["everything"]
    if missing:
        raise SystemExit(f"ci_local: the build is not complete ({', '.join(missing)}); `build --run` first")
    r.use_scripts()
    r.check_source()
    import ci_release
    import ci_sign
    import release_emergency as em
    import release_keys as rk
    from common import sha256_file
    kind, version = r.state["kind"], r.state["version"]
    if kind == "release":
        require_unpublished(r.state["commit"])
    route = "none" if a.no_authenticode else "signpath"
    if r.state.get("authenticode", route) != route:
        raise SystemExit("ci_local: this run was sealed the other way (SignPath or --no-authenticode); start a new build")
    if route == "signpath" and not r.state.get("sealed") and not a.signed_layout:
        raise SystemExit("ci_local: give --signed-layout with the zip from SignPath, or --no-authenticode")
    mark = security_mark(r)
    if kind == "release" and not r.state.get("textsConfirmed"):
        confirm_public_texts(r, mark)
        r.save(textsConfirmed=True)
    layout, trust = r.out / "layout", r.dir / "trust" / "trust-pq"
    br_sign, key, pq, classic, pw = ci_sign.setup_key(
        argparse.Namespace(vault=a.vault, br_sign=str(r.out / "tools" / "br-sign.exe")), version, kind)
    auth = ["--require-authenticode"] if route == "signpath" else []
    if not r.state.get("sealed"):
        if route == "signpath":
            take_signed_layout(r, Path(a.signed_layout))
        ci_release_step(r, "seal", "--out", str(r.out), "--trust-kind", kind, "--commit", r.state["commit"],
                        "--run-id", r.state["runId"], *auth)
        r.save(sealed=True, authenticode=route)
    info = json.loads((r.out / "build-info.json").read_text(encoding="utf-8"))
    setup = r.out / f"BetterRecall-Setup-{version}.exe"
    if not r.state.get("packed"):
        request = r.dir / "request"
        request.mkdir(exist_ok=True)
        integrity = request / "integrity.json"
        shutil.copy2(layout / "integrity.json", integrity)
        if sha256_file(integrity) != info["integritySha256"]:
            raise SystemExit("ci_local: integrity.json changed after it was sealed; start a new build")
        rk.run([str(br_sign), "sign-file", str(integrity), "--kind", "integrity", "--key", str(key), "--trust", str(pq),
                "--version", version], pw)
        ci_release_step(r, "pack", "--out", str(r.out), "--trust", str(trust), "--sig", str(request / "integrity.sig.json"),
                        "--expect-run", r.state["runId"], "--expect-kind", kind, "--expect-integrity", info["integritySha256"])
        shutil.copy2(setup, r.dir / "signpath" / setup.name)
        r.save(packed=sha256_file(setup))
    if route == "signpath" and not r.state.get("installerSigned"):
        if not a.signed_installer:
            print(f"packed. Send {r.dir / 'signpath' / setup.name} to SignPath, then run this command again with "
                  "--signed-installer <file from SignPath>")
            return
        built, signed = (r.dir / "signpath" / setup.name).read_bytes(), Path(a.signed_installer).read_bytes()
        why = signature_problem(built, signed)
        if why:
            raise SystemExit(f"ci_local: {a.signed_installer} {why}")
        setup.write_bytes(signed)
        ci_release.require_authenticode([setup])
        r.save(installerSigned=sha256_file(setup))
    if sha256_file(setup) != (r.state.get("installerSigned") or r.state["packed"]):
        raise SystemExit(f"ci_local: {setup} changed after it was packed; start a new build")
    ci_release_step(r, "update", "--out", str(r.out), *auth)
    ci_sign.sh(em.make_command(br_sign, r.out / "update.json", mark), capture=False)
    release = r.dir / "release"
    if release.exists():
        shutil.rmtree(release)
    release.mkdir()
    for name in (setup.name, f"BetterRecall-Setup-{version}.notices.txt", "update.json", em.MARK, "build-info.json",
                 "build-stamp.json"):
        shutil.copy2(r.out / name, release / name)
    problems = em.file_problems(release, mark)
    exes = json.loads((release / "build-info.json").read_text(encoding="utf-8")).get("exes") or {}
    problems += ci_sign.symbol_problems(release / setup.name, r.out / "symbols", exes)
    if problems:
        raise SystemExit("ci_local: " + "\n  ".join(problems))
    update = [str(release / "update.json"), "--kind", "update", "--trust", str(pq), "--classic-trust", str(classic),
              "--version", version]
    rk.run([str(br_sign), "sign-file", *update, "--key", str(key)], pw)
    ci_sign.sh([str(br_sign), "verify-file", *update], capture=False)
    ci_sign.sign_emergency(br_sign, release, key, pq, classic, version, pw)
    ci_sign._KEY.clear()
    shutil.copytree(r.out / "symbols", r.dir / "symbols", dirs_exist_ok=True)
    print(f"release files ready: {release}\n{setup.name} sha256 {sha256_file(release / setup.name)}\n"
          f"Authenticode: {'valid (SignPath)' if route == 'signpath' else 'NOT SIGNED; the release text must say so'}\n"
          f"{r.dir / 'symbols'} is for crash reports: keep it, do not publish it.")
    if kind == "test":
        print("TEST trust chain: this build is for checks only and must never be published.")
    else:
        print("Nothing was pushed. Tag the last public commit, and publish the code and the details after 2 days at the "
              "earliest (docs/procedures/release-procedure.md, section 7).")


def _self_test() -> None:
    sys.path.insert(0, str(ROOT / "Scripts"))
    import build_installer as bi
    import tempfile
    import types

    def refused(fn, *args) -> str:
        try:
            fn(*args)
        except SystemExit as e:
            return str(e.code)
        raise AssertionError(f"{fn.__name__} accepted {args}")

    built = bi._make_synthetic_pe(["KERNEL32.dll"]) + b"abc"
    opt = int.from_bytes(built[0x3C:0x40], "little") + 24
    entry = opt + (96 if int.from_bytes(built[opt:opt + 2], "little") == 0x10B else 112) + 32

    def sign(data: bytes, cert: bytes = b"C" * 16) -> bytes:
        body = bytearray(data + bytes(-len(data) % 8))
        at = len(body)
        body[opt + 64:opt + 68] = b"\x01\x02\x03\x04"
        body[entry:entry + 8] = at.to_bytes(4, "little") + len(cert).to_bytes(4, "little")
        return bytes(body) + cert
    assert signature_problem(built, sign(built)) is None
    assert "more than its signature" in signature_problem(built, sign(built[:-1] + b"X"))
    assert "more than its signature" in signature_problem(built, sign(built + b"X" * 8))
    assert signature_problem(built, sign(built) + b"more"), "bytes after the signature"
    assert signature_problem(built, b"no program")
    base = {"commit": "a" * 40, "version": "0.8.1", "runId": "1", "reason": REASON, "checksTarget": "t"}
    with tempfile.TemporaryDirectory(dir=os.environ.get("BR_TEST_TMP") or None) as td:
        r = Run(Path(td))
        r.save(**base, kind="release", skipChecks=False, done=[])
        names = [s[0] for s in steps(r)]
        workflow = (ROOT / ".github" / "workflows" / "release-build.yml").read_text(encoding="utf-8")
        for name, cmd, _, _ in steps(r):
            words = [c for c in cmd if not c.startswith(("-X", "utf8")) and "\\" not in c and not c.startswith(("release", "test"))]
            line = next((x for x in workflow.splitlines() if all(w in x for w in words if w != "--")), None)
            assert line, f"release-build.yml has no step like {name}: {words}"
        assert {"clippy", "tests", "conformance"} <= set(names)
        jobs = workflow[workflow.index("\n  checks:"):workflow.index("\n  seal:")]
        ours = [" ".join(s[1]) for s in steps(r)]
        for line in jobs.splitlines():
            line = line.split("run:")[-1].strip()
            if line.startswith(("python ", "cargo ")):
                words = [w for w in re.sub(r'"[^"]*\$[^"]*"', "", line.replace("python -X utf8", "python")).split() if w not in ("python", "|")]
                assert any(all(w in o.split() for w in words) for o in ours), f"ci_local has no step for: {line}"
        assert "not complete" in refused(cmd_sign, argparse.Namespace(run=td)), "a release with an open step is never signed"
        assert "in a terminal" in _without_tty(lambda: refused(confirm_public_texts, r, {"reason": "x"}))
        assert "not confirmed" in refused(confirm_public_texts, r, {"reason": "x"}, lambda _: "yes")
        confirm_public_texts(r, {"reason": "x"}, lambda _: "0.8.1")
    assert "--test only" in refused(new_run, types.SimpleNamespace(test=False, skip_checks=True))
    real = globals()["git"]
    try:
        globals()["git"] = lambda *a, **k: "  origin/v080\n" if a[0] == "branch" else ""
        assert "already on GitHub" in refused(require_unpublished, "a" * 40)
        globals()["git"] = lambda *a, **k: ""
        require_unpublished("a" * 40)
    finally:
        globals()["git"] = real
    os.environ["GH_TOKEN"], old = "x", os.environ.get("GH_TOKEN")
    assert "GH_TOKEN" not in base_env()
    os.environ.pop("GH_TOKEN") if old is None else os.environ.update(GH_TOKEN=old)
    print("ci_local self-test ok")


def _without_tty(fn):
    import types
    stdin, sys.stdin = sys.stdin, types.SimpleNamespace(isatty=lambda: False)
    try:
        return fn()
    finally:
        sys.stdin = stdin


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--self-test", action="store_true")
    sub = ap.add_subparsers(dest="cmd")
    b = sub.add_parser("build")
    b.add_argument("--run", default="", help="go on with this run folder")
    b.add_argument("--work", default="", help="folder for new runs (default: artifacts/ci-local); a short path is best")
    b.add_argument("--reason", default=REASON, help="one neutral sentence, shown to users")
    b.add_argument("--test", action="store_true", help="throwaway test trust chain; never published")
    b.add_argument("--skip-checks", action="store_true", help="with --test: leave out texts, clippy and tests")
    b.add_argument("--min-free", type=int, default=MIN_FREE_GB, help="free space in GB that a new run needs")
    s = sub.add_parser("sign")
    s.add_argument("--run", required=True)
    s.add_argument("--vault", default="")
    s.add_argument("--signed-layout", default="", help="signpath/layout.zip as it came back from SignPath")
    s.add_argument("--signed-installer", default="", help="the installer as it came back from SignPath")
    s.add_argument("--no-authenticode", action="store_true", help="release without SignPath")
    a = ap.parse_args()
    if a.self_test:
        _self_test()
        return
    if not a.cmd:
        ap.error("missing command")
    if a.cmd == "sign" and a.no_authenticode and (a.signed_layout or a.signed_installer):
        ap.error("--no-authenticode does not go with files from SignPath")
    {"build": cmd_build, "sign": cmd_sign}[a.cmd](a)


if __name__ == "__main__":
    main()
