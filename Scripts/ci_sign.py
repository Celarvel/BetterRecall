# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""PC side of the CI release pipeline (docs\procedures\ci-release-pipeline.md): the release key signs here, never on CI.

  python Scripts/ci_sign.py seal --run <release-build run id> [--vault DIR] [--br-sign EXE] [--no-push]
  python Scripts/ci_sign.py update --run <release-pack run id> [--vault DIR] [--br-sign EXE]
  python Scripts/ci_sign.py pins [--vault DIR] [--check]
  python Scripts/ci_sign.py release [--run <release-build run id>] [--test] [--vault DIR] [--br-sign EXE]
  python Scripts/ci_sign.py --self-test

seal    downloads the small "seal-request" artifact of a release-build run (integrity.json + build-info.json),
        checks the run (workflow file, success, commit) and the GitHub attestation, signs integrity.json with
        the release key, pushes the signature as one commit on top of the built commit to the branch
        release-sigs/<version>-<run id> and starts release-pack on main for it. A run with the test trust
        chain goes to dry-run-sigs/<version>-<run id> instead, and that push starts release-pack. A valid
        signature that is already on GitHub is used again, so a run that stopped halfway can be repeated.
update  downloads the "release" artifact of a release-pack run into artifacts\release-ci\<version>\, checks
        the run, the attestations and that update.json names the installer's hash, then signs update.json
        (update.pq.sig.json + update.sig.json). The folder then holds what docs\procedures\release-procedure.md publishes,
        plus symbols\: the exes and PDBs of the release-build run, checked against the exes in the installer.
        They map tester crash lines to functions (symbolize_crash.py). Keep them, do not publish them.
release the whole round with one passphrase prompt: starts release-build on main (or continues --run),
        waits for it (approve its seal job on GitHub), does seal, waits for release-pack, does update. The
        passphrase stays in this process's memory until the end and is never written anywhere. After any stop,
        `release --run <release-build run id>` goes on from where it was.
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
from common import sha256_file  # noqa: E402

REPO = "Celarvel/BetterRecall"
BUILD_WORKFLOW = ".github/workflows/release-build.yml"
PACK_WORKFLOW = ".github/workflows/release-pack.yml"
TEST_TRUST = ROOT / "ci" / "test-trust"
PINS = ROOT / "ci" / "trust-pins.json"
REQUEST_DIR = "ci/release-request"
TMP = ROOT / "artifacts" / "ci-sign"
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
SIG_PREFIX = {"release": "release-sigs", "test": "dry-run-sigs"}
NETWORK_TRIES = 40


def sh(cmd: list[str], capture: bool = True, cwd: Path | None = None) -> str:
    env = os.environ.copy()
    env.pop(rk.PASS_ENV, None)
    r = subprocess.run(cmd, env=env, text=True, capture_output=capture, cwd=cwd)
    if r.returncode != 0:
        err = (r.stderr or "").strip() if capture else ""
        raise SystemExit(f"ci_sign: failed ({r.returncode}): {' '.join(cmd[:4])} ... {err}")
    return (r.stdout or "").strip() if capture else ""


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


def attest(path: Path, workflow: str, commit: str) -> None:
    sh(["gh", "attestation", "verify", str(path), "--repo", REPO, "--signer-workflow", f"{REPO}/{workflow}",
        "--source-digest", commit, "--deny-self-hosted-runners"])
    print(f"attestation ok: {path.name} built by {workflow} at {commit}")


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
            have = {p.name: sha256_file(p) for p in d.glob("trust-*.json")}
            if have != pins.get(chain, {}):
                raise SystemExit(f"ci_sign: ci/trust-pins.json does not match the vault's {chain} files; run "
                                 f"`python Scripts/ci_sign.py pins --check`, commit it on main and build again")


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


def workflow_runs(workflow: str, branch: str, event: str) -> list[dict]:
    runs = json.loads(sh(["gh", "api", f"repos/{REPO}/actions/runs"
                                       f"?branch={branch}&event={event}&per_page=50"])).get("workflow_runs", [])
    return [r for r in runs if r.get("path", "").split("@")[0] == workflow]


def pack_runs(kind: str, branch: str) -> list[dict]:
    where = ("main", "workflow_dispatch") if kind == "release" else (branch, "push")
    return [r for r in workflow_runs(PACK_WORKFLOW, *where) if r.get("display_title") == f"release-pack {branch}"]


def newest(runs: list[dict]) -> dict:
    return max(runs, key=lambda r: r["id"], default={"id": 0})


def wait_new_run(list_runs, after: int, what: str, tries: int = 40) -> str:
    for _ in range(tries):
        try:
            run = newest(list_runs())
        except SystemExit as e:
            print(f"GitHub did not answer ({e.code}); trying again", flush=True)
            run = newest([])
        if run["id"] > after:
            return str(run["id"])
        time.sleep(15)
    raise SystemExit(f"ci_sign: GitHub shows no new {what} run after {tries * 15 // 60} minutes; look at "
                     f"https://github.com/{REPO}/actions before you start another one")


def wait_run(run_id: str) -> None:
    print(f"waiting for run {run_id}: https://github.com/{REPO}/actions/runs/{run_id}", flush=True)
    failures = 0
    while True:
        subprocess.run(["gh", "run", "watch", run_id, "--repo", REPO, "--interval", "30"],
                       env={k: v for k, v in os.environ.items() if k != rk.PASS_ENV})
        try:
            status = json.loads(sh(["gh", "api", f"repos/{REPO}/actions/runs/{run_id}"])).get("status")
            failures = 0
        except SystemExit as e:
            failures += 1
            if failures >= NETWORK_TRIES:
                raise
            status = f"unknown ({e.code})"
        if status == "completed":
            return
        print(f"run {run_id} is {status}; still waiting", flush=True)
        time.sleep(30)


def pushed_signature(branch: str, head: str, request: dict) -> str | None:
    line = sh(["git", "ls-remote", "origin", f"refs/heads/{branch}"], cwd=ROOT)
    if not line:
        return None
    commit = line.split()[0]
    sh(["git", "fetch", "--quiet", "origin", f"refs/heads/{branch}"], cwd=ROOT)
    names = [f"{REQUEST_DIR}/ci-request.json", f"{REQUEST_DIR}/integrity.sig.json"]
    parents = sh(["git", "rev-list", "--parents", "-n", "1", commit], cwd=ROOT).split()[1:]
    if parents != [head] or sorted(sh(["git", "diff", "--no-renames", "--name-only", head, commit], cwd=ROOT).split()) != names \
            or json.loads(sh(["git", "show", f"{commit}:{names[0]}"], cwd=ROOT)) != request:
        raise SystemExit(f"ci_sign: {branch} is already on GitHub but does not hold the signature request of this "
                         f"run; look at it, delete the branch and run this again")
    return commit


def emergency_inputs(a: argparse.Namespace) -> list[str]:
    if not getattr(a, "emergency", False):
        return []
    return ["-f", "emergency=true", "-f", f"emergency_class={a.emergency_class}",
            "-f", f"emergency_reason={a.emergency_reason}"]


_CONFIRMED: list[tuple[str, dict]] = []


def emergency_plan(a: argparse.Namespace, version: str) -> dict | None:
    import release_emergency as em
    on = getattr(a, "emergency", False)
    mark = em.planned(version, on, getattr(a, "emergency_class", ""), getattr(a, "emergency_reason", ""),
                      lambda: rk.find_br_sign(getattr(a, "br_sign", None)))
    if mark and not on and (version, mark) not in _CONFIRMED:
        em.confirm_carried(version, mark)
        _CONFIRMED.append((version, mark))
    if mark:
        print(f"EMERGENCY MARK: PCs with a {em.line_name(version)} version older than {mark['emergencySince']} install "
              f"this release at once.\n  class {mark['class']}, reason shown to users: {mark['reason']}")
    return mark


def sign_emergency(br_sign: Path, folder: Path, key: Path, pq: Path, classic: Path, version: str, pw: str) -> None:
    import release_emergency as em
    args = [str(folder / em.MARK), "--kind", "emergency", "--trust", str(pq), "--classic-trust", str(classic),
            "--version", version]
    rk.run([str(br_sign), "sign-file", *args, "--key", str(key)], pw)
    sh([str(br_sign), "verify-file", *args], capture=False)


def start_pack(kind: str, branch: str, before: list[dict], pushed_now: bool,
               extra: list[str] | None = None) -> str:
    last = newest(before)
    if not pushed_now and last["id"]:
        if last.get("status") != "completed" or last.get("conclusion") == "success":
            print(f"release-pack run {last['id']} already works on {branch}")
            return str(last["id"])
        if kind == "test":
            raise SystemExit(f"ci_sign: release-pack run {last['id']} is {last.get('conclusion')}; run "
                             f"`gh run rerun {last['id']} --repo {REPO}`, then this command again")
    if kind == "release":
        sh(["gh", "workflow", "run", Path(PACK_WORKFLOW).name, "--repo", REPO, "--ref", "main",
            "-f", f"sig_branch={branch}", *(extra or [])])
    run_id = wait_new_run(lambda: pack_runs(kind, branch), last["id"], f"release-pack ({branch})")
    print(f"release-pack run {run_id} started for {branch}")
    return run_id


def cmd_seal(a: argparse.Namespace) -> str:
    run = run_info(a.run, BUILD_WORKFLOW)
    head = run["head_sha"]
    d = download(a.run, "seal-request", TMP / f"seal-{a.run}")
    integrity, build_info = d / "integrity.json", d / "build-info.json"
    attest(integrity, BUILD_WORKFLOW, head)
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
    emergency_plan(a, version)
    br_sign, key, pq, _, pw = setup_key(a, version, kind)
    request = {"format": 1, "version": version, "buildRunId": a.run, "buildCommit": head,
               "trustKind": kind, "integritySha256": info["integritySha256"]}
    branch = f"{SIG_PREFIX[kind]}/{version}-{a.run}"
    verify = [str(br_sign), "verify-file", str(integrity), "--kind", "integrity", "--trust", str(pq),
              "--version", version]
    before = pack_runs(kind, branch)
    commit = pushed_signature(branch, head, request)
    if commit:
        (d / "integrity.sig.json").write_text(
            sh(["git", "show", f"{commit}:{REQUEST_DIR}/integrity.sig.json"], cwd=ROOT) + "\n", encoding="utf-8")
        sh(verify, capture=False)
        print(f"{branch} ({commit}) already holds this run's signature; using it")
        return start_pack(kind, branch, before, pushed_now=False, extra=emergency_inputs(a))
    rk.run([str(br_sign), "sign-file", str(integrity), "--kind", "integrity", "--key", str(key),
            "--trust", str(pq), "--version", version], pw)
    sh(verify, capture=False)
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
            print(f"signature commit {commit} (not pushed; --no-push). Push it with:\n"
                  f"  git push origin {commit}:refs/heads/{branch}\n"
                  f"then run this command again without --no-push to start release-pack.")
            return ""
        sh(["git", "push", "--quiet", "origin", f"{commit}:refs/heads/{branch}"], cwd=wt)
        print(f"pushed {branch} ({commit})")
    finally:
        sh(["git", "worktree", "remove", "--force", str(wt)], cwd=ROOT)
    return start_pack(kind, branch, before, pushed_now=True, extra=emergency_inputs(a))


def symbol_problems(setup: Path, symbols: Path, exes: dict[str, dict]) -> list[str]:
    """The payload is packed with zstd, which Python 3.12 cannot unpack: the CRC and size in the zip directory show
    that `exes` (written by ci_release.py pack) describes the exes in this installer."""
    import zipfile
    import symbolize_crash as sc
    with zipfile.ZipFile(setup) as z:
        packed = {i.filename: (i.CRC, i.file_size) for i in z.infolist() if i.filename.lower().endswith(".exe")}
    problems = [f"{n}: build-info.json does not describe the exe in {setup.name}" for n in sorted(packed.keys() | exes.keys())
                if n not in exes or packed.get(n) != (exes[n].get("crc32"), exes[n].get("size"))]
    stub = sc.codeview(setup)
    shipped = {n: (e.get("guid"), e.get("pdb")) for n, e in exes.items() if e.get("pdb")}
    if stub:
        shipped[setup.name] = (str(stub[0]), stub[2])
    for name in [*exes, setup.name]:
        found = shipped.get(name)
        pdb = symbols / Path(found[1]).name if found else None
        if pdb is None or not pdb.is_file() or str(sc.pdb_guid(pdb)) != found[0]:
            problems.append(f"{name}: {'no PDB name in the exe' if not found else f'{pdb.name} missing or of another build'}")
    return problems


def cmd_update(a: argparse.Namespace) -> None:
    run = run_info(a.run, PACK_WORKFLOW)
    source = "release" if (run.get("event"), run.get("head_branch")) == ("workflow_dispatch", "main") else "test"
    if source == "test" and not run.get("head_branch", "").startswith(SIG_PREFIX["test"] + "/"):
        raise SystemExit(f"ci_sign: run {a.run} is a {run.get('event')} on {run.get('head_branch')}; release-pack "
                         f"runs count from main (release) or a {SIG_PREFIX['test']}/ branch (dry run) only")
    staging = download(a.run, "release", TMP / f"release-{a.run}")
    attest(staging / "build-info.json", PACK_WORKFLOW, run["head_sha"])
    info = json.loads((staging / "build-info.json").read_text(encoding="utf-8"))
    version, kind = info["version"], info["trustKind"]
    if kind != source:
        raise SystemExit(f"ci_sign: run {a.run} packed a {kind} build but is a {source} run")
    build_run = getattr(a, "build_run", "")
    if build_run and str(info.get("buildRunId")) != build_run:
        raise SystemExit(f"ci_sign: run {a.run} packed build run {info.get('buildRunId')}, not {build_run}")
    setup = staging / f"BetterRecall-Setup-{version}.exe"
    update = staging / "update.json"
    for p in (setup, update):
        attest(p, PACK_WORKFLOW, run["head_sha"])
    upd = json.loads(update.read_bytes())
    digest = sha256_file(setup)
    if upd.get("version") != version or upd.get("sha256") != digest or upd.get("size") != setup.stat().st_size \
            or upd.get("installer") != setup.name:
        raise SystemExit(f"ci_sign: update.json {upd} does not describe {setup.name} ({digest})")
    print(f"run {a.run}: {setup.name}, {setup.stat().st_size} bytes, sha256 {digest}, trust {kind.upper()}")
    import release_emergency as em
    mark = emergency_plan(a, version)
    wrong = em.file_problems(staging, mark)
    if wrong:
        raise SystemExit("ci_sign: " + "; ".join(wrong) + ". Give the same --emergency options to seal and update.")
    if mark:
        attest(staging / em.MARK, PACK_WORKFLOW, run["head_sha"])
    import ci_release
    unsigned = ci_release.authenticode_problems([setup])
    if info.get("installerAuthenticode") and unsigned:
        raise SystemExit(f"ci_sign: CI says SignPath signed the installer, but: {unsigned[0]}")
    print("installer Authenticode: " + ("NOT SIGNED (SignPath off); release notes must say so" if unsigned
                                        else "valid"))
    built_by = str(info["buildRunId"])
    run_info(built_by, BUILD_WORKFLOW)
    symbols = download(built_by, "symbols", TMP / f"symbols-{built_by}")
    problems = symbol_problems(setup, symbols, info.get("exes") or {})
    if problems:
        raise SystemExit("ci_sign: the symbols of the release-build run do not match the installer:\n  "
                         + "\n  ".join(problems))
    print(f"symbols ok: {len(list(symbols.glob('*.pdb')))} PDBs match the exes in {setup.name}")
    br_sign, key, pq, classic, pw = setup_key(a, version, kind)
    rk.run([str(br_sign), "sign-file", str(update), "--kind", "update", "--key", str(key), "--trust", str(pq),
            "--classic-trust", str(classic), "--version", version], pw)
    sh([str(br_sign), "verify-file", str(update), "--kind", "update", "--trust", str(pq),
        "--classic-trust", str(classic), "--version", version], capture=False)
    if mark:
        sign_emergency(br_sign, staging, key, pq, classic, version, pw)
    dest = ROOT / "artifacts" / ("release-ci" if kind == "release" else "release-ci-test") / version
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(staging, dest)
    shutil.copytree(symbols, dest / "symbols")
    print(f"release files ready: {dest} (symbols\\ is for crash reports: keep it, do not publish it)")
    if kind == "test":
        print("TEST trust chain: this build is for pipeline checks only and must never be published.")


def cmd_release(a: argparse.Namespace) -> None:
    import build_installer as bi
    kind = "test" if a.test else "release"
    version = bi.read_cargo_version()
    emergency_plan(a, version)
    setup_key(a, version, kind)
    if a.run:
        run_a = a.run
    else:
        if a.test:
            raise SystemExit("ci_sign: --test needs --run (test builds start from a push to ci/dry-run)")
        def builds() -> list[dict]:
            return workflow_runs(BUILD_WORKFLOW, "main", "workflow_dispatch")
        last = newest(builds())["id"]
        sh(["gh", "workflow", "run", Path(BUILD_WORKFLOW).name, "--repo", REPO, "--ref", "main",
            "-f", "trust=release"])
        run_a = wait_new_run(builds, last, "release-build")
        print("release-build started; approve its seal job (environment release-signing) when GitHub asks.")
    print(f"if this stops, go on with: python Scripts/ci_sign.py release --run {run_a}{' --test' if a.test else ''}")
    wait_run(run_a)
    a.run = run_a
    run_b = cmd_seal(a)
    wait_run(run_b)
    a.run, a.build_run = run_b, run_a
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


def _self_test() -> None:
    import types
    g = globals()
    saved = {k: g[k] for k in ("sh", "subprocess", "time", "download")}
    calls: list[str] = []
    answers: dict[str, list] = {}

    def fake_sh(cmd, capture=True, cwd=None):
        line = " ".join(map(str, cmd))
        calls.append(line)
        for key, queue in answers.items():
            if key in line and queue:
                got = queue.pop(0) if len(queue) > 1 else queue[0]
                if isinstance(got, SystemExit):
                    raise got
                return got if isinstance(got, str) else json.dumps(got)
        return ""

    def refused(fn, *args, **kw) -> str:
        try:
            fn(*args, **kw)
        except SystemExit as e:
            return str(e.code)
        raise AssertionError(f"{fn.__name__} accepted {args} {kw}")

    g["sh"] = fake_sh
    g["subprocess"] = types.SimpleNamespace(run=lambda *a, **k: types.SimpleNamespace(returncode=1))
    g["time"] = types.SimpleNamespace(sleep=lambda s: None)
    try:
        answers["runs/7"] = [{"status": "in_progress"}, SystemExit("no network"), {"status": "completed"}]
        wait_run("7")
        assert len(calls) == 3, "s20 C4: wait_run went on although the run was still in progress"

        lists = iter([SystemExit("no network"), [{"id": 3}], [{"id": 3}, {"id": 4}]])

        def flaky_list():
            got = next(lists)
            if isinstance(got, SystemExit):
                raise got
            return got
        assert wait_new_run(flaky_list, 3, "x") == "4", "s20 C4: a network drop lost the id of the run just started"

        def run(run_id, title, **kw):
            return {"id": run_id, "path": PACK_WORKFLOW, "display_title": f"release-pack {title}", **kw}

        rel, dry = "release-sigs/1.0.0-5", "dry-run-sigs/1.0.0-5"
        old = run(10, rel, status="completed", conclusion="failure")
        new = run(12, rel, status="queued")
        answers.clear()
        answers["event=workflow_dispatch"] = [{"workflow_runs": [run(13, "release-sigs/1.0.0-9"), old]},
                                              {"workflow_runs": [new, old]}]
        calls.clear()
        assert start_pack("release", rel, [old], pushed_now=False) == "12", \
            "s20 C4: a new run is the one with a larger id, whatever the PC clock says"
        assert calls[0].startswith("gh workflow run release-pack.yml") and "--ref main" in calls[0] \
            and f"sig_branch={rel}" in calls[0], "s20 C2: release-pack starts from main with the branch as input"
        calls.clear()
        urgent = argparse.Namespace(emergency=True, emergency_class="privacy", emergency_reason="Why it hurries")
        answers["event=workflow_dispatch"] = [{"workflow_runs": [new, old]}]
        start_pack("release", rel, [old], pushed_now=False, extra=emergency_inputs(urgent))
        assert "emergency=true" in calls[0] and "emergency_reason=Why it hurries" in calls[0], \
            "U4: release-pack gets the emergency options of ci_sign"
        assert emergency_inputs(argparse.Namespace()) == [], "U4: off by default"
        import release_emergency as em
        carried, asked = {"class": "privacy", "reason": "Why", "emergencySince": "0.8.1"}, []
        real_em = em.planned, em.confirm_carried
        em.planned, em.confirm_carried = lambda *_: dict(carried), lambda v, m: asked.append((v, m["reason"]))
        try:
            for a in (argparse.Namespace(), argparse.Namespace(), urgent):
                assert emergency_plan(a, "0.8.2") == carried
            assert asked == [("0.8.2", "Why")], "review 2: a carried mark is confirmed once, one asked for is not"
            carried["reason"] = "Other"
            emergency_plan(argparse.Namespace(), "0.8.2")
            assert len(asked) == 2, "review 2: a mark that changed meanwhile is asked for again"
        finally:
            em.planned, em.confirm_carried = real_em
            _CONFIRMED.clear()
        calls.clear()
        done = run(12, rel, status="completed", conclusion="success")
        assert start_pack("release", rel, [done, old], pushed_now=False) == "12" and not calls, \
            "s20 C4: a second try uses the release-pack run that already did the work"
        answers.clear()
        answers["event=push"] = [{"workflow_runs": [run(20, dry)]}]
        assert start_pack("test", dry, [], pushed_now=True) == "20"
        assert not any("workflow run" in c for c in calls), "a dry run starts from its push only"

        head, commit = "a" * 40, "b" * 40
        request = {"format": 1, "buildRunId": "5"}
        assert pushed_signature(rel, head, request) is None
        good = {"ls-remote": [f"{commit}\trefs/heads/{rel}"], "rev-list": [f"{commit} {head}"],
                "git diff": [f"{REQUEST_DIR}/ci-request.json\n{REQUEST_DIR}/integrity.sig.json"],
                "git show": [json.dumps(request)]}
        answers.update({k: list(v) for k, v in good.items()})
        assert pushed_signature(rel, head, request) == commit, "s20 C4: a pushed signature is used again"
        for key, bad in (("rev-list", f"{commit} {'c' * 40}"), ("git diff", "rust/evil.rs"), ("git show", "{}")):
            answers.update({k: list(v) for k, v in good.items()})
            answers[key] = [bad]
            assert "does not hold" in refused(pushed_signature, rel, head, request), key

        def pack_run(event, branch):
            return {"path": PACK_WORKFLOW, "status": "completed", "conclusion": "success", "event": event,
                    "head_branch": branch, "repository": {"full_name": REPO}, "head_repository": {"full_name": REPO}}
        for event, branch in (("push", rel), ("workflow_dispatch", "evil"), ("push", "main")):
            answers.clear()
            answers["runs/30"] = [pack_run(event, branch)]
            assert "count from main" in refused(cmd_update, argparse.Namespace(run="30")), \
                "s20 C2: a release-pack run from a pushed branch is never signed as a release"
        answers.clear()
        answers["runs/30"] = [{**pack_run("workflow_dispatch", "main"), "head_sha": "a" * 40}]
        answers["attestation verify"] = [SystemExit("no attestation")]
        g["download"] = lambda *a: Path("no-such-folder")
        calls.clear()
        assert refused(cmd_update, argparse.Namespace(run="30")) == "no attestation" and "build-info.json" in calls[-1], \
            "review of fix080-ci M2: the symbol records come from build-info.json, so it is attested before it is read"
    finally:
        g.update(saved)
    import tempfile
    with tempfile.TemporaryDirectory(dir=os.environ.get("BR_TEST_TMP") or None) as td:
        pq, classic, pins = Path(td, "trust-pq"), Path(td, "trust"), Path(td, "pins.json")
        for d in (pq, classic):
            d.mkdir()
            (d / "trust-1.json").write_text("one", encoding="utf-8")
        g["PINS"], real = pins, PINS
        try:
            pins.write_text(json.dumps({d.name: {p.name: sha256_file(p) for p in d.iterdir()} for d in (pq, classic)}),
                            encoding="utf-8")
            check_vault_kind("release", pq, classic)
            (pq / "trust-2.json").write_text("two", encoding="utf-8")
            assert "does not match" in refused(check_vault_kind, "release", pq, classic), \
                "CI review 2026-12-22: a trust file missing from the pins (a revoked key) went unnoticed"
        finally:
            g["PINS"] = real
        import uuid
        import zipfile
        import build_installer as bi
        import ci_release
        layout, symbols, setup = Path(td, "layout"), Path(td, "symbols"), Path(td, "Setup.exe")
        guids = {"a.exe": uuid.uuid4(), "worker/b.exe": uuid.uuid4(), setup.name: uuid.uuid4()}
        symbols.mkdir()
        (layout / "worker").mkdir(parents=True)
        for n, guid in guids.items():
            pdb = Path(n).stem + ".pdb"
            exe = b"MZ..RSDS" + guid.bytes_le + b"\x01\0\0\0" + pdb.encode() + b"\0"
            (setup if n == setup.name else layout / n).write_bytes(exe)
            bi._write_test_pdb(symbols / pdb, guid)
        with zipfile.ZipFile(setup, "a") as z:
            for n in ("a.exe", "worker/b.exe"):
                z.write(layout / n, n)
        data = setup.read_bytes()
        at = data.index(b"PK\x01\x02")
        setup.write_bytes(data[:at] + data[at:].replace(b"PK\x01\x02\x14\x03\x14\0\0\0\0\0", b"PK\x01\x02\x3f\x03\x3f\0\0\0\x5d\0")
                          .replace(b"PK\x01\x02\x14\0\x14\0\0\0\0\0", b"PK\x01\x02\x3f\0\x3f\0\0\0\x5d\0"))
        with zipfile.ZipFile(setup) as z:
            assert {i.compress_type for i in z.infolist()} == {93}, "the test installer is marked as zstd"
        exes = ci_release.exe_records(layout)
        assert symbol_problems(setup, symbols, exes) == [], \
            "0.8.0 merge: Setup payloads are zstd since 0.8.0, and the symbol check could not read the exes in them"
        assert len(symbol_problems(setup, symbols, {})) == 2, symbol_problems(setup, symbols, {})
        wrong = {**exes, "a.exe": {**exes["a.exe"], "crc32": 1}}
        assert "does not describe" in symbol_problems(setup, symbols, wrong)[0]
        bi._write_test_pdb(symbols / "b.pdb", uuid.uuid4())
        assert symbol_problems(setup, symbols, exes) == ["worker/b.exe: b.pdb missing or of another build"]
    print("ci_sign self-test ok")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--self-test", action="store_true")
    sub = ap.add_subparsers(dest="cmd")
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
    for p in sub.choices.values():
        p.add_argument("--emergency", action="store_true",
                       help="installed versions with the same major.minor install this release at once; critical fixes only")
        p.add_argument("--emergency-class", default="", help="privacy, data-loss, security or other-critical")
        p.add_argument("--emergency-reason", default="", help="one plain English sentence, shown to users")
    p = sub.add_parser("pins")
    p.add_argument("--vault", default="")
    p.add_argument("--check", action="store_true")
    a = ap.parse_args()
    if a.self_test:
        _self_test()
        return
    if not a.cmd:
        ap.error("missing command")
    if getattr(a, "br_sign", None) == "":
        a.br_sign = None
    logged({"seal": cmd_seal, "update": cmd_update, "release": cmd_release, "pins": cmd_pins}[a.cmd], a)


if __name__ == "__main__":
    main()
