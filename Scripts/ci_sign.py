# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""PC side of the CI release pipeline (docs\ci-release-pipeline.md): the release key signs here, never on CI.

  python Scripts/ci_sign.py seal --run <release-build run id> [--vault DIR] [--br-sign EXE] [--no-push]
  python Scripts/ci_sign.py update --run <release-pack run id> [--vault DIR] [--br-sign EXE]
  python Scripts/ci_sign.py pins [--vault DIR] [--check]
  python Scripts/ci_sign.py release [--run <release-build run id>] [--test] [--vault DIR] [--br-sign EXE]

seal    downloads the small "seal-request" artifact of a release-build run (integrity.json + build-info.json),
        checks the run (workflow file, success, commit) and the GitHub attestation, signs integrity.json with
        the release key and pushes the signature as one commit on top of the built commit to the branch
        release-sigs/<version>-<run id>. That push starts release-pack.
update  downloads the "release" artifact of a release-pack run into artifacts\release-ci\<version>\, checks
        the run, the attestations and that update.json names the installer's hash, then signs update.json
        (update.pq.sig.json + update.sig.json). The folder then holds what docs\release-procedure.md publishes.
release the whole round with one passphrase prompt: starts release-build on main (or continues --run),
        waits for it (approve its seal job on GitHub), does seal, waits for release-pack, does update. The
        passphrase stays in this process's memory until the end and is never written anywhere.
Every run writes artifacts\ci-sign\ci-sign-<command>-<time>.log (all checks, results and the error that
stopped it; never the passphrase).
pins    writes ci\trust-pins.json (SHA-256 of the public trust files in the vault); --check also compares
        them with the GitHub release tagged "trust".

The passphrase is asked for in the terminal and goes to br-sign only (release_keys.py). br-sign is the one
built on this PC (CARGO_TARGET_DIR or --br-sign), never a binary from a CI artifact. A run built with the
test trust chain (ci\test-trust) is signed only with a vault whose chain is that test chain, and a release
run only with a vault whose chain is not.
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "Scripts"))
import release_keys as rk  # noqa: E402

REPO = "Celarvel/BetterRecall"
BUILD_WORKFLOW = ".github/workflows/release-build.yml"
PACK_WORKFLOW = ".github/workflows/release-pack.yml"
TEST_TRUST = ROOT / "ci" / "test-trust"
PINS = ROOT / "ci" / "trust-pins.json"
REQUEST_DIR = "ci/release-request"
TMP = ROOT / "artifacts" / "ci-sign"
SHA_RE = re.compile(r"^[0-9a-f]{40}$")


def sh(cmd: list[str], capture: bool = True, cwd: Path | None = None) -> str:
    env = os.environ.copy()
    env.pop(rk.PASS_ENV, None)
    r = subprocess.run(cmd, env=env, text=True, capture_output=capture, cwd=cwd)
    if r.returncode != 0:
        err = (r.stderr or "").strip() if capture else ""
        raise SystemExit(f"ci_sign: failed ({r.returncode}): {' '.join(cmd[:4])} ... {err}")
    return (r.stdout or "").strip() if capture else ""


def sha256_file(p: Path) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def job_ok(run_id: str, job: str) -> bool:
    jobs = json.loads(sh(["gh", "api", f"repos/{REPO}/actions/runs/{run_id}/jobs"])).get("jobs", [])
    return any(j.get("name") == job and j.get("conclusion") == "success" for j in jobs)


def run_info(run_id: str, workflow: str) -> dict:
    if not run_id.isdigit():
        raise SystemExit("ci_sign: --run must be a run id (digits)")
    info = json.loads(sh(["gh", "api", f"repos/{REPO}/actions/runs/{run_id}"]))
    if info.get("path", "").split("@")[0] != workflow:
        raise SystemExit(f"ci_sign: run {run_id} is {info.get('path')}, not {workflow}")
    if info.get("status") != "completed":
        raise SystemExit(f"ci_sign: run {run_id} is still {info.get('status')}")
    if info.get("conclusion") != "success":
        if workflow != BUILD_WORKFLOW or not job_ok(run_id, "seal"):
            raise SystemExit(f"ci_sign: run {run_id} is {info.get('conclusion')}, not a success")
        info["checksFailed"] = True
    if info.get("repository", {}).get("full_name") != REPO or info.get("head_repository", {}).get("full_name") != REPO:
        raise SystemExit(f"ci_sign: run {run_id} did not build {REPO} itself")
    return info


def download(run_id: str, name: str, dest: Path) -> Path:
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)
    sh(["gh", "run", "download", run_id, "--repo", REPO, "--name", name, "--dir", str(dest)], capture=False)
    return dest


def attest(path: Path, workflow: str) -> None:
    sh(["gh", "attestation", "verify", str(path), "--repo", REPO,
        "--signer-workflow", f"{REPO}/{workflow}"])
    print(f"attestation ok: {path.name} built by {workflow}")


def vault_chains(vault: Path) -> tuple[Path, Path, Path]:
    info = json.loads((vault / "vault.json").read_text(encoding="utf-8"))
    key = vault / info["release"][-1]["file"]
    pq, classic = vault / "trust-pq", vault / "trust"
    for p in (key, pq / "trust-1.json", classic / "trust-1.json"):
        if not p.is_file():
            raise SystemExit(f"ci_sign: {p} missing in the vault")
    return key, pq, classic


def same_chain(a: Path, b: Path) -> bool:
    names = sorted(p.name for p in a.glob("trust-*.json"))
    return names == sorted(p.name for p in b.glob("trust-*.json")) and all(
        (a / n).read_bytes() == (b / n).read_bytes() for n in names)


def check_vault_kind(kind: str, pq: Path, classic: Path) -> None:
    is_test = same_chain(pq, TEST_TRUST / "trust-pq") and same_chain(classic, TEST_TRUST / "trust")
    if kind == "test" and not is_test:
        raise SystemExit("ci_sign: this run embeds the TEST trust chain; sign it with the test vault only")
    if kind == "release" and is_test:
        raise SystemExit("ci_sign: this run embeds the release trust chain but the vault is the test vault")
    if kind == "release":
        pins = json.loads(PINS.read_text(encoding="utf-8"))
        for chain, d in (("trust", classic), ("trust-pq", pq)):
            for name, want in pins.get(chain, {}).items():
                if sha256_file(d / name) != want:
                    raise SystemExit(f"ci_sign: vault {chain}/{name} differs from ci/trust-pins.json")


_KEY: dict = {}


def setup_key(a: argparse.Namespace, version: str, kind: str) -> tuple[Path, Path, Path, Path, str]:
    vault = Path(a.vault) if a.vault else rk.default_vault()
    key, pq, classic = vault_chains(vault)
    check_vault_kind(kind, pq, classic)
    if "pw" not in _KEY:
        br_sign = rk.find_br_sign(a.br_sign)
        _KEY["br_sign"] = br_sign
        _KEY["pw"] = rk.check_passphrase(br_sign, key, pq, version)
    return _KEY["br_sign"], key, pq, classic, _KEY["pw"]


def cmd_seal(a: argparse.Namespace) -> str:
    run = run_info(a.run, BUILD_WORKFLOW)
    head = run["head_sha"]
    d = download(a.run, "seal-request", TMP / f"seal-{a.run}")
    integrity, build_info = d / "integrity.json", d / "build-info.json"
    attest(integrity, BUILD_WORKFLOW)
    info = json.loads(build_info.read_text(encoding="utf-8"))
    manifest = json.loads(integrity.read_bytes())
    if info.get("buildCommit") != head or str(info.get("buildRunId")) != a.run:
        raise SystemExit(f"ci_sign: build-info.json names {info.get('buildCommit')} / run {info.get('buildRunId')}, "
                         f"the run built {head} / {a.run}")
    if sha256_file(integrity) != info.get("integritySha256") or manifest.get("version") != info.get("version"):
        raise SystemExit("ci_sign: integrity.json does not match build-info.json")
    version, kind = info["version"], info["trustKind"]
    if run.get("checksFailed"):
        if kind != "test":
            raise SystemExit(f"ci_sign: run {a.run} failed its checks; release builds need a fully green run")
        print("note: checks failed in this TEST run; signing anyway to exercise the pipeline")
    if kind == "release" and (run.get("event") != "workflow_dispatch" or run.get("head_branch") != "main"):
        raise SystemExit("ci_sign: release builds must come from a workflow_dispatch run on main")
    print(f"run {a.run}: {run.get('event')} on {run.get('head_branch')} at {head}")
    print(f"version {version}, trust {kind.upper()}, {len(manifest.get('files', []))} files in integrity.json")
    br_sign, key, pq, _, pw = setup_key(a, version, kind)
    rk.run([str(br_sign), "sign-file", str(integrity), "--kind", "integrity", "--key", str(key),
            "--trust", str(pq), "--version", version], pw)
    sh([str(br_sign), "verify-file", str(integrity), "--kind", "integrity", "--trust", str(pq),
        "--version", version], capture=False)
    request = {"format": 1, "version": version, "buildRunId": a.run, "buildCommit": head,
               "trustKind": kind, "integritySha256": info["integritySha256"]}
    branch = f"release-sigs/{version}-{a.run}"
    wt = TMP / f"wt-{a.run}"
    if wt.exists():
        sh(["git", "worktree", "remove", "--force", str(wt)], cwd=ROOT)
    sh(["git", "fetch", "--quiet", "origin", head], cwd=ROOT)
    sh(["git", "worktree", "add", "--detach", str(wt), head], cwd=ROOT)
    try:
        req_dir = wt / REQUEST_DIR
        req_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(d / "integrity.sig.json", req_dir / "integrity.sig.json")
        (req_dir / "ci-request.json").write_text(json.dumps(request, indent=1) + "\n", encoding="utf-8")
        sh(["git", "add", "--", f"{REQUEST_DIR}/integrity.sig.json", f"{REQUEST_DIR}/ci-request.json"], cwd=wt)
        sh(["git", "commit", "--quiet", "-m", f"release-sigs: integrity signature for {version} (run {a.run})"], cwd=wt)
        commit = sh(["git", "rev-parse", "HEAD"], cwd=wt)
        if getattr(a, "no_push", False):
            print(f"signature commit {commit} (not pushed; --no-push). Push with:\n"
                  f"  git push origin {commit}:refs/heads/{branch}")
            return branch
        sh(["git", "push", "--quiet", "origin", f"{commit}:refs/heads/{branch}"], cwd=wt)
        print(f"pushed {branch} ({commit}); release-pack starts on it.")
        return branch
    finally:
        sh(["git", "worktree", "remove", "--force", str(wt)], cwd=ROOT)


def cmd_update(a: argparse.Namespace) -> None:
    run = run_info(a.run, PACK_WORKFLOW)
    if not run.get("head_branch", "").startswith("release-sigs/"):
        raise SystemExit(f"ci_sign: run {a.run} ran on {run.get('head_branch')}, not a release-sigs branch")
    staging = download(a.run, "release", TMP / f"release-{a.run}")
    info = json.loads((staging / "build-info.json").read_text(encoding="utf-8"))
    version, kind = info["version"], info["trustKind"]
    setup = staging / f"BetterRecall-Setup-{version}.exe"
    update = staging / "update.json"
    for p in (setup, update):
        attest(p, PACK_WORKFLOW)
    upd = json.loads(update.read_bytes())
    digest = sha256_file(setup)
    if upd.get("version") != version or upd.get("sha256") != digest or upd.get("size") != setup.stat().st_size \
            or upd.get("installer") != setup.name:
        raise SystemExit(f"ci_sign: update.json {upd} does not describe {setup.name} ({digest})")
    print(f"run {a.run}: {setup.name}, {setup.stat().st_size} bytes, sha256 {digest}, trust {kind.upper()}")
    import ci_release
    unsigned = ci_release.authenticode_problems([setup])
    if info.get("installerAuthenticode") and unsigned:
        raise SystemExit(f"ci_sign: CI says SignPath signed the installer, but: {unsigned[0]}")
    print("installer Authenticode: " + ("NOT SIGNED (SignPath off); release notes must say so" if unsigned
                                        else "valid"))
    br_sign, key, pq, classic, pw = setup_key(a, version, kind)
    rk.run([str(br_sign), "sign-file", str(update), "--kind", "update", "--key", str(key), "--trust", str(pq),
            "--classic-trust", str(classic), "--version", version], pw)
    sh([str(br_sign), "verify-file", str(update), "--kind", "update", "--trust", str(pq),
        "--classic-trust", str(classic), "--version", version], capture=False)
    dest = ROOT / "artifacts" / ("release-ci" if kind == "release" else "release-ci-test") / version
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(staging, dest)
    print(f"release files ready: {dest}")
    if kind == "test":
        print("TEST trust chain: this build is for pipeline checks only and must never be published.")


def wait_run(run_id: str) -> None:
    print(f"waiting for run {run_id}: https://github.com/{REPO}/actions/runs/{run_id}", flush=True)
    subprocess.run(["gh", "run", "watch", run_id, "--repo", REPO, "--interval", "30"],
                   env={k: v for k, v in os.environ.items() if k != rk.PASS_ENV})


def find_run(workflow: str, branch: str, event: str, after: float, timeout: int = 900) -> str:
    deadline = time.time() + timeout
    while time.time() < deadline:
        runs = json.loads(sh(["gh", "api", f"repos/{REPO}/actions/runs"
                                           f"?branch={branch}&event={event}&per_page=20"])).get("workflow_runs", [])
        for r in runs:
            if r.get("path") != workflow:
                continue
            created = dt.datetime.strptime(r["created_at"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)
            if created.timestamp() >= after - 5:
                return str(r["id"])
        time.sleep(15)
    raise SystemExit(f"ci_sign: no {workflow} run on {branch} appeared within {timeout} s")


def cmd_release(a: argparse.Namespace) -> None:
    import build_installer as bi
    kind = "test" if a.test else "release"
    version = bi.read_cargo_version()
    setup_key(a, version, kind)
    if a.run:
        run_a = a.run
    else:
        if a.test:
            raise SystemExit("ci_sign: --test needs --run (test builds start from a push to ci/dry-run)")
        start = time.time()
        sh(["gh", "workflow", "run", Path(BUILD_WORKFLOW).name, "--repo", REPO, "--ref", "main",
            "-f", "trust=release"])
        run_a = find_run(BUILD_WORKFLOW, "main", "workflow_dispatch", start, timeout=120)
        print("release-build started; approve its seal job (environment release-signing) when GitHub asks.")
    wait_run(run_a)
    a.run = run_a
    start = time.time()
    branch = cmd_seal(a)
    run_b = find_run(PACK_WORKFLOW, branch, "push", start)
    wait_run(run_b)
    a.run = run_b
    cmd_update(a)
    _KEY.clear()


def cmd_pins(a: argparse.Namespace) -> None:
    vault = Path(a.vault) if a.vault else rk.default_vault()
    _, pq, classic = vault_chains(vault)
    pins = {chain: {p.name: sha256_file(p) for p in sorted(d.glob("trust-*.json"))}
            for chain, d in (("trust", classic), ("trust-pq", pq))}
    if a.check:
        for chain, files in pins.items():
            for name, want in files.items():
                asset = name.replace("trust-", "trust-pq-", 1) if chain == "trust-pq" else name
                url = f"https://github.com/{REPO}/releases/download/trust/{asset}"
                with urllib.request.urlopen(url, timeout=60) as r:
                    got = hashlib.sha256(r.read()).hexdigest()
                if got != want:
                    raise SystemExit(f"ci_sign: {url} differs from the vault's {chain}/{name}")
                print(f"ok: {asset}")
    PINS.parent.mkdir(parents=True, exist_ok=True)
    PINS.write_text(json.dumps(pins, indent=1) + "\n", encoding="utf-8")
    print(f"wrote {PINS}; commit it")


class _Tee:
    def __init__(self, stream, log):
        self.stream, self.log = stream, log

    def write(self, text):
        self.stream.write(text)
        self.log.write(text)
        self.log.flush()
        return len(text)

    def flush(self):
        self.stream.flush()
        self.log.flush()


def logged(fn, a: argparse.Namespace) -> None:
    TMP.mkdir(parents=True, exist_ok=True)
    path = TMP / f"ci-sign-{a.cmd}-{dt.datetime.now():%Y%m%d-%H%M%S}.log"
    with open(path, "w", encoding="utf-8") as log:
        out, err = sys.stdout, sys.stderr
        sys.stdout, sys.stderr = _Tee(out, log), _Tee(err, log)
        try:
            print(f"ci_sign {a.cmd} started {dt.datetime.now():%Y-%m-%d %H:%M:%S}")
            fn(a)
            print("ci_sign: done")
        except SystemExit as e:
            if e.code not in (None, 0):
                print(f"ERROR: {e.code}", file=sys.stderr)
                print("nothing after the failed check was signed or pushed", file=sys.stderr)
            raise
        except BaseException:
            import traceback
            traceback.print_exc()
            raise
        finally:
            sys.stdout, sys.stderr = out, err
            print(f"log: {path}")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("seal", "update"):
        p = sub.add_parser(name)
        p.add_argument("--run", required=True)
        p.add_argument("--vault", default="")
        p.add_argument("--br-sign", default="")
        if name == "seal":
            p.add_argument("--no-push", action="store_true")
    p = sub.add_parser("release")
    p.add_argument("--run", default="", help="release-build run to continue from (default: start one on main)")
    p.add_argument("--test", action="store_true", help="dry run with the test trust chain and the test vault")
    p.add_argument("--vault", default="")
    p.add_argument("--br-sign", default="")
    p = sub.add_parser("pins")
    p.add_argument("--vault", default="")
    p.add_argument("--check", action="store_true")
    a = ap.parse_args()
    if getattr(a, "br_sign", None) == "":
        a.br_sign = None
    logged({"seal": cmd_seal, "update": cmd_update, "release": cmd_release, "pins": cmd_pins}[a.cmd], a)


if __name__ == "__main__":
    main()
