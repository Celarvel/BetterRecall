# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""CI halves of the release build (docs\procedures\ci-release-pipeline.md); none of them touches a private key.

  python Scripts/ci_release.py trust --kind test|release --out DIR
  python Scripts/ci_release.py test-dlls --out DIR
  python Scripts/ci_release.py seal --out OUT --trust-kind test|release --commit SHA --run-id ID [--require-authenticode]
  python Scripts/ci_release.py pack --out OUT --trust DIR --sig FILE --expect-run ID --expect-kind K --expect-integrity SHA
  python Scripts/ci_release.py update --out OUT [--require-authenticode]
  python Scripts/ci_release.py check-request --file ci-request.json --parent SHA
  python Scripts/ci_release.py release-flags -- COMMAND ...
  python Scripts/ci_release.py --self-test

trust      lays out the public trust chains as trust\ (classical) and trust-pq\ (hybrid): the test chain from
           ci\test-trust\, or the release chain from the GitHub release tagged "trust", checked against the
           SHA-256 pins in ci\trust-pins.json.
test-dlls  stages the pinned native DLLs (native_deps.py, GenAI runtime included) flat into one folder for
           BR_NATIVE_DIR, so debug test binaries find sqlite3mc, onnxruntime and openvino.
seal       runs on OUT\layout and OUT\tools from `build_installer.py --ci-stage layout` (after SignPath has
           signed the layout binaries): adds the stub as BetterRecall-Setup.exe, writes the unsigned
           integrity.json and OUT\build-info.json.
pack       copies the release-key signature in, checks it and the layout against the trust chain, packs the
           installer, writes its notices and notes the CRC, size and PDB of every packed exe in build-info.json.
update     writes the unsigned update.json for the packed installer.
emergency  writes the unsigned emergency.json for a release that must install at once, or for one after it.
release-flags  runs COMMAND with the compiler flags of a release build (build_env.shipped_env), so the conformance
           layout and its tests reuse the crates of the release build instead of compiling them all again.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.request
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "Scripts"))
from common import sha256_file  # noqa: E402

TEST_TRUST = ROOT / "ci" / "test-trust"
PINS = ROOT / "ci" / "trust-pins.json"
TRUST_RELEASE_URL = "https://github.com/Celarvel/BetterRecall/releases/download/trust/"
SETUP_EXE = "BetterRecall-Setup.exe"
SIG_NAME = "integrity.sig.json"
REQUEST_KEYS = {"format", "version", "buildRunId", "buildCommit", "trustKind", "integritySha256"}
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$")


def run(cmd: list[str]) -> None:
    print("+", " ".join(cmd), flush=True)
    env = os.environ.copy()
    env.pop("BR_SIGN_PASSPHRASE", None)
    r = subprocess.run(cmd, env=env)
    if r.returncode != 0:
        raise SystemExit(f"ci_release: failed ({r.returncode}): {cmd[0]}")


def read_version() -> str:
    import build_installer as bi
    return bi.check_version(bi.read_cargo_version())


def release_asset_name(chain: str, file_name: str) -> str:
    return file_name.replace("trust-", "trust-pq-", 1) if chain == "trust-pq" else file_name


def cmd_trust(a: argparse.Namespace) -> None:
    out = Path(a.out).resolve()
    if out.exists():
        shutil.rmtree(out)
    if a.kind == "test":
        shutil.copytree(TEST_TRUST, out)
        print(f"ci_release: TEST trust chain (throwaway keys) -> {out}")
        return
    if not PINS.is_file():
        raise SystemExit(f"ci_release: {PINS} missing; the maintainer commits it (ci_sign.py pins)")
    pins = json.loads(PINS.read_text(encoding="utf-8"))
    for chain in ("trust", "trust-pq"):
        files = pins.get(chain) or {}
        if "trust-1.json" not in files:
            raise SystemExit(f"ci_release: {PINS} has no {chain}/trust-1.json pin")
        for name, want in files.items():
            if not re.fullmatch(r"trust-\d+(\.sig)?\.json", name) or not HEX64_RE.match(want):
                raise SystemExit(f"ci_release: bad pin {chain}/{name}")
            url = TRUST_RELEASE_URL + release_asset_name(chain, name)
            with urllib.request.urlopen(url, timeout=60) as r:
                data = r.read()
            got = hashlib.sha256(data).hexdigest()
            if got != want:
                raise SystemExit(f"ci_release: {url} has SHA-256 {got}, pinned {want}")
            dest = out / chain / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
            print(f"ci_release: {chain}/{name} ok ({got[:16]})")


def cmd_test_dlls(a: argparse.Namespace) -> None:
    import native_deps
    out = Path(a.out).resolve()
    with tempfile.TemporaryDirectory(dir=out.parent if out.parent.is_dir() else None) as tmp:
        staged = native_deps.stage(Path(tmp))
        out.mkdir(parents=True, exist_ok=True)
        for f in staged:
            if f.suffix.lower() != ".dll":
                continue
            dest = out / f.name
            if not dest.exists():
                shutil.copy2(f, dest)
    n = len(list(out.glob("*.dll")))
    print(f"ci_release: {n} native DLLs in {out} (set BR_NATIVE_DIR to it)")


OWN_BINARIES = ("BetterRecall.Agent.exe", "betterrecall.exe", "betterrecall-mcp.exe", "worker/BetterRecall.Worker.exe",
                "ui/BetterRecall.UI.exe", "avif.dll", "jxl.dll", "jxl_cms.dll", "jxl_threads.dll")


def authenticode_problems(files: list[Path]) -> list[str]:
    paths = ",".join("'" + str(f).replace("'", "''") + "'" for f in files)
    script = (f"@({paths}) | ForEach-Object {{ $s = Get-AuthenticodeSignature -LiteralPath $_; "
              "if ($s.Status -ne 'Valid') { \"$_ $($s.Status)\" } }")
    r = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", script],
                       capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"ci_release: Authenticode check failed: {r.stderr.strip()}")
    return [line for line in r.stdout.splitlines() if line.strip()]


def require_authenticode(files: list[Path]) -> None:
    missing = [f for f in files if not f.is_file()]
    if missing:
        raise SystemExit(f"ci_release: missing {', '.join(map(str, missing))}")
    problems = authenticode_problems(files)
    if problems:
        raise SystemExit("ci_release: not Authenticode-signed:\n  " + "\n  ".join(problems))
    print(f"ci_release: Authenticode ok on {len(files)} file(s)")


def tools_of(out: Path) -> tuple[Path, Path]:
    sign = out / "tools" / "br-sign.exe"
    stub = out / "tools" / "br-installer.exe"
    for p in (sign, stub):
        if not p.is_file():
            raise SystemExit(f"ci_release: {p} missing (run build_installer.py --ci-stage layout first)")
    return sign, stub


def cmd_seal(a: argparse.Namespace) -> None:
    out = Path(a.out).resolve()
    layout = out / "layout"
    if not layout.is_dir():
        raise SystemExit(f"ci_release: {layout} missing")
    if not SHA_RE.match(a.commit):
        raise SystemExit("ci_release: --commit must be a full 40-hex commit id")
    sign, stub = tools_of(out)
    version = read_version()
    stamp = json.loads((out / "build-stamp.json").read_text(encoding="utf-8"))
    if stamp.get("version") != version or stamp.get("dev") or stamp.get("handcheck"):
        raise SystemExit(f"ci_release: layout stamp {stamp} does not match release {version}")
    if a.require_authenticode:
        require_authenticode([layout / rel for rel in OWN_BINARIES])
    for stale in layout.glob("trust-*.json"):
        stale.unlink()
    shutil.copy2(stub, layout / SETUP_EXE)
    run([str(sign), "manifest", str(layout), "--version", version, "--unsigned"])
    integrity = layout / "integrity.json"
    info = {
        "format": 1,
        "version": version,
        "buildRunId": str(a.run_id),
        "buildCommit": a.commit,
        "trustKind": a.trust_kind,
        "integritySha256": sha256_file(integrity),
    }
    (out / "build-info.json").write_text(json.dumps(info, indent=1) + "\n", encoding="utf-8")
    print(f"ci_release: sealed {version}: integrity.json {info['integritySha256']}")


def exe_records(layout: Path) -> dict[str, dict]:
    import symbolize_crash as sc
    records = {}
    for p in sorted(layout.rglob("*.exe")):
        if p.name == SETUP_EXE:
            continue
        data = p.read_bytes()
        found = sc.codeview_of(data)
        records[p.relative_to(layout).as_posix()] = {
            "crc32": zlib.crc32(data), "size": len(data),
            "guid": str(found[0]) if found else "", "pdb": found[2] if found else ""}
    return records


def cmd_pack(a: argparse.Namespace) -> None:
    out = Path(a.out).resolve()
    layout = out / "layout"
    trust = Path(a.trust).resolve()
    sign, _ = tools_of(out)
    info = json.loads((out / "build-info.json").read_text(encoding="utf-8"))
    version = info["version"]
    if version != read_version():
        raise SystemExit(f"ci_release: seal is {version}, this checkout is {read_version()}")
    if str(info["buildRunId"]) != a.expect_run or info["trustKind"] != a.expect_kind \
            or info["integritySha256"] != a.expect_integrity:
        raise SystemExit(f"ci_release: seal {info} is not the signed request (run {a.expect_run}, {a.expect_kind})")
    integrity = layout / "integrity.json"
    if sha256_file(integrity) != info["integritySha256"]:
        raise SystemExit("ci_release: integrity.json differs from the one run A sealed")
    shutil.copy2(Path(a.sig), layout / SIG_NAME)
    run([str(sign), "verify-file", str(integrity), "--kind", "integrity", "--trust", str(trust),
         "--version", version])
    run([str(sign), "verify", str(layout), "--trust", str(trust)])
    setup_out = out / f"BetterRecall-Setup-{version}.exe"
    run([str(sign), "pack", "--stub", str(layout / SETUP_EXE), "--layout", str(layout), "--version", version,
         "--out", str(setup_out), "--trust", str(trust)])
    info["exes"] = exe_records(layout)
    (out / "build-info.json").write_text(json.dumps(info, indent=1) + "\n", encoding="utf-8")
    import release_layout
    release_layout.write_installer_notices(out / f"BetterRecall-Setup-{version}.notices.txt")
    print(f"ci_release: packed {setup_out.name}, {setup_out.stat().st_size} bytes, sha256 {sha256_file(setup_out)}")


def cmd_update(a: argparse.Namespace) -> None:
    out = Path(a.out).resolve()
    sign, _ = tools_of(out)
    info = json.loads((out / "build-info.json").read_text(encoding="utf-8"))
    version = info["version"]
    setup = out / f"BetterRecall-Setup-{version}.exe"
    if a.require_authenticode:
        require_authenticode([setup])
    run([str(sign), "update", "--installer", str(setup), "--version", version, "--out", str(out), "--unsigned"])
    info["installerAuthenticode"] = bool(a.require_authenticode)
    info["installerSha256"] = sha256_file(setup)
    info["updateSha256"] = sha256_file(out / "update.json")
    (out / "build-info.json").write_text(json.dumps(info, indent=1) + "\n", encoding="utf-8")
    print(f"ci_release: update.json for {setup.name} ({info['installerSha256']})")


def cmd_emergency(a: argparse.Namespace) -> None:
    import release_emergency as em
    out = Path(a.out).resolve()
    sign, _ = tools_of(out)
    info = json.loads((out / "build-info.json").read_text(encoding="utf-8"))
    env = os.environ
    mark = em.planned(info["version"], env.get("EMERGENCY") == "true", env.get("EMERGENCY_CLASS", ""),
                      env.get("EMERGENCY_REASON", ""), lambda: sign)
    if mark is None:
        print("ci_release: normal release, no emergency.json")
        return
    run(em.make_command(sign, out / "update.json", mark))
    if env.get("GITHUB_OUTPUT"):
        with open(env["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
            f.write("made=true\n")
    print(f"ci_release: emergency.json since {mark['emergencySince']} ({mark['class']}: {mark['reason']})")


def check_request(req: dict, parent: str) -> dict:
    if set(req) != REQUEST_KEYS or req.get("format") != 1:
        raise SystemExit(f"ci_release: ci-request.json keys {sorted(req)} != {sorted(REQUEST_KEYS)}")
    if req["trustKind"] not in ("test", "release"):
        raise SystemExit("ci_release: trustKind must be test or release")
    if not str(req["buildRunId"]).isdigit():
        raise SystemExit("ci_release: buildRunId must be a number")
    if not VERSION_RE.match(str(req["version"])):
        raise SystemExit("ci_release: bad version")
    if not SHA_RE.match(req["buildCommit"]) or not HEX64_RE.match(req["integritySha256"]):
        raise SystemExit("ci_release: bad buildCommit or integritySha256")
    if req["buildCommit"] != parent:
        raise SystemExit(f"ci_release: signature commit's parent {parent} is not the built commit {req['buildCommit']}")
    return req


def cmd_check_request(a: argparse.Namespace) -> None:
    req = check_request(json.loads(Path(a.file).read_text(encoding="utf-8")), a.parent)
    gh_out = os.environ.get("GITHUB_OUTPUT")
    lines = [f"run_id={req['buildRunId']}", f"version={req['version']}", f"trust_kind={req['trustKind']}",
             f"integrity_sha256={req['integritySha256']}"]
    if gh_out:
        with open(gh_out, "a", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")
    print("\n".join(lines))


def release_flags_env(env: dict[str, str]) -> dict[str, str]:
    import build_env
    import dev_build
    return build_env.shipped_env(env, dev_build.cargo_target_dir(env))


def cmd_release_flags(a: argparse.Namespace) -> None:
    cmd = a.command[1:] if a.command[:1] == ["--"] else a.command
    if not cmd:
        raise SystemExit("ci_release: release-flags needs a command after --")
    if cmd[0] == "python":
        cmd = [sys.executable, *cmd[1:]]
    print("+", " ".join(cmd), flush=True)
    r = subprocess.run(cmd, env=release_flags_env(dict(os.environ)))
    if r.returncode != 0:
        raise SystemExit(f"ci_release: failed ({r.returncode}): {' '.join(cmd)}")


def _self_test() -> None:
    good = {"format": 1, "version": "0.7.0-beta", "buildRunId": "123", "buildCommit": "a" * 40,
            "trustKind": "test", "integritySha256": "b" * 64}
    assert check_request(dict(good), "a" * 40)["buildRunId"] == "123"
    for bad, parent in (({**good, "extra": 1}, "a" * 40), (good, "c" * 40),
                        ({**good, "trustKind": "dev"}, "a" * 40), ({**good, "buildRunId": "1;x"}, "a" * 40),
                        ({**good, "version": "0.7.0\nx=1"}, "a" * 40)):
        try:
            check_request(bad, parent)
        except SystemExit:
            continue
        raise AssertionError(f"accepted {bad} / {parent}")
    assert release_asset_name("trust-pq", "trust-1.sig.json") == "trust-pq-1.sig.json"
    assert release_asset_name("trust", "trust-2.json") == "trust-2.json"
    for chain in ("trust", "trust-pq"):
        assert (TEST_TRUST / chain / "trust-1.json").is_file(), chain
    xml = (ROOT / "ci" / "signpath" / "layout.xml").read_text(encoding="utf-8")
    listed = tuple(re.findall(r'<pe-file path="([^"]+)"', xml))
    assert listed == OWN_BINARIES, f"ci/signpath/layout.xml lists {listed}, OWN_BINARIES is {OWN_BINARIES}"
    print("ci_release self-test ok")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--self-test", action="store_true")
    sub = ap.add_subparsers(dest="cmd")
    t = sub.add_parser("trust")
    t.add_argument("--kind", choices=("test", "release"), required=True)
    t.add_argument("--out", required=True)
    d = sub.add_parser("test-dlls")
    d.add_argument("--out", required=True)
    s = sub.add_parser("seal")
    s.add_argument("--out", required=True)
    s.add_argument("--trust-kind", choices=("test", "release"), required=True)
    s.add_argument("--commit", required=True)
    s.add_argument("--run-id", required=True)
    s.add_argument("--require-authenticode", action="store_true",
                   help="refuse unless BetterRecall's own binaries are Authenticode-signed (after SignPath)")
    p = sub.add_parser("pack")
    p.add_argument("--out", required=True)
    p.add_argument("--trust", required=True)
    p.add_argument("--sig", required=True)
    p.add_argument("--expect-run", required=True)
    p.add_argument("--expect-kind", choices=("test", "release"), required=True)
    p.add_argument("--expect-integrity", required=True)
    u = sub.add_parser("update")
    u.add_argument("--out", required=True)
    u.add_argument("--require-authenticode", action="store_true",
                   help="refuse unless the installer is Authenticode-signed (after SignPath)")
    e = sub.add_parser("emergency", help="reads EMERGENCY, EMERGENCY_CLASS and EMERGENCY_REASON from the environment")
    e.add_argument("--out", required=True)
    c = sub.add_parser("check-request")
    c.add_argument("--file", required=True)
    c.add_argument("--parent", required=True)
    f = sub.add_parser("release-flags")
    f.add_argument("command", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    if a.self_test:
        _self_test()
        return
    handlers = {"trust": cmd_trust, "test-dlls": cmd_test_dlls, "seal": cmd_seal, "pack": cmd_pack,
                "update": cmd_update, "emergency": cmd_emergency, "check-request": cmd_check_request, "release-flags": cmd_release_flags}
    if a.cmd not in handlers:
        ap.error("missing command")
    try:
        handlers[a.cmd](a)
    except (SystemExit, Exception) as e:
        detail = e.code if isinstance(e, SystemExit) else f"{type(e).__name__}: {e}"
        if detail not in (None, 0) and os.environ.get("GITHUB_ACTIONS") == "true":
            msg = str(detail).replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
            print(f"::error title=ci_release {a.cmd}::{msg}", flush=True)
            summary = os.environ.get("GITHUB_STEP_SUMMARY")
            if summary:
                with open(summary, "a", encoding="utf-8") as f:
                    f.write(f"### ci_release {a.cmd} failed\n\n```\n{detail}\n```\n")
        raise


if __name__ == "__main__":
    main()
