# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""Release keys for BetterRecall: the first key ceremony and signing a release (K5).

User decision 2026-11-30: one script makes the keys and signs, and the keys live in the
maintainer's OneDrive. Every private key is passphrase-encrypted (PKCS#8, scrypt + AES-256),
so the synced files alone cannot sign anything. The passphrase is asked for here and handed to
br-sign through BR_SIGN_PASSPHRASE; it never goes on a command line or to disk.

Vault layout (default %OneDrive%\BetterRecall\release-keys):
  root-1\root.pem  root-1\root.pub     three root keys (threshold 2) that sign trust files
  root-2\...       root-3\...
  release\release-1.pem  release-1.pub the key that signs installers and updates
  trust\trust-1.json  trust-1.sig.json public; upload to the GitHub release tagged "trust"
  *.mldsa65                             0.4.5: ML-DSA-65 half next to every key file (same passphrase)
  trust-pq\trust-1.json ...             0.4.5: hybrid chain (ECDSA P-256 + ML-DSA-65), embedded in builds
  publish\trust-pq-1.json ...           copies named as the GitHub "trust" release needs them
  vault.json                            keyids, owner, dates (no secrets)

Usage:
  python Scripts/release_keys.py ceremony --owner "Name (@handle)" [--vault DIR] [--br-sign EXE]
  python Scripts/release_keys.py ceremony --pq [--vault DIR] [--br-sign EXE]
  python Scripts/release_keys.py sign [--vault DIR] [--rebuild | --resign] [--br-sign EXE] [-- <extra build_installer.py args>]

`sign` checks the passphrase first (br-sign key-check; asks again on a typo), then rebuilds only
when the build inputs changed: if the output folder's build-stamp.json matches the committed
inputs (rust, src, assets, version, trust-1.json) it re-signs the existing layout
(build_installer.py --skip-build, about half a minute). --rebuild forces a full build, --resign
forces re-signing. Keep the same CARGO_TARGET_DIR between releases so a rebuild only compiles
what changed.
  python Scripts/release_keys.py status [--vault DIR] [--br-sign EXE]

`ceremony --pq` (0.4.5) adds the ML-DSA-65 halves to an existing vault and signs the hybrid chain
trust-pq with two roots, so all three root private keys must be in the vault for it. A new vault
gets both chains at once. With trust-pq present, `sign` embeds the hybrid chain and still signs
update.sig.json with the classical chain for 0.4.4 and older.

The root keys only need to come out again to sign a new trust file (renewal every 9 months,
rotation, revocation); see rust\crates\br-sign\README.md. Moving root-2 and root-3 to separate
offline copies (USB drives) and deleting them from OneDrive restores the "separate places" the
two-of-three design assumes; `status` warns while all three sit in the vault.
"""
from __future__ import annotations

import argparse
import datetime as dt
import getpass
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PASS_ENV = "BR_SIGN_PASSPHRASE"
MIN_PASS = 12
TRUST_MONTHS = 12


def default_vault() -> Path:
    one = os.environ.get("OneDrive") or os.environ.get("OneDriveConsumer")
    if not one:
        raise SystemExit("OneDrive not found (no %OneDrive%); pass --vault")
    return Path(one) / "BetterRecall" / "release-keys"


def find_br_sign(arg: str | None) -> Path:
    if arg:
        p = Path(arg)
        if not p.is_file():
            raise SystemExit(f"br-sign not found: {p}")
        return p
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "artifacts" / "cargo"))
    for sub in ("crt-static/release", "release", "debug"):
        p = target / sub / "br-sign.exe"
        if p.is_file():
            return p
    raise SystemExit("br-sign.exe not built; run `cargo build -p br-sign --release` or pass --br-sign")


def ask_passphrase(confirm: bool) -> str:
    # Set by an unattended run (the K5 sandbox rehearsal with throwaway keys); otherwise asked.
    pw = os.environ.get(PASS_ENV) or getpass.getpass("Key passphrase: ")
    if PASS_ENV in os.environ:
        if len(pw) < MIN_PASS:
            raise SystemExit(f"the passphrase needs at least {MIN_PASS} characters")
        return pw
    if confirm:
        if len(pw) < MIN_PASS:
            raise SystemExit(f"the passphrase needs at least {MIN_PASS} characters")
        if getpass.getpass("Again: ") != pw:
            raise SystemExit("the passphrases differ")
    return pw


def run(cmd: list[str], pw: str | None = None, capture: bool = False) -> str:
    env = os.environ.copy()
    env.pop(PASS_ENV, None)
    if pw is not None:
        env[PASS_ENV] = pw
    r = subprocess.run(cmd, env=env, text=True, capture_output=capture)
    if r.returncode != 0:
        msg = (r.stderr or "").strip() if capture else ""
        raise SystemExit(f"failed ({r.returncode}): {' '.join(cmd[:3])} ... {msg}")
    return (r.stdout or "").strip() if capture else ""


def keygen(br_sign: Path, role: str, priv: Path, pub: Path, pw: str) -> str:
    priv.parent.mkdir(parents=True, exist_ok=True)
    return run([str(br_sign), "keygen", "--role", role, "--encrypt", "--private", str(priv),
                "--public", str(pub)], pw, capture=True)


def months_from_now(months: int) -> str:
    now = dt.datetime.now(dt.timezone.utc).replace(microsecond=0)
    y, m = divmod(now.month - 1 + months, 12)
    try:
        end = now.replace(year=now.year + y, month=m + 1)
    except ValueError:  # 31st into a short month
        end = now.replace(year=now.year + y, month=m + 1, day=28)
    return end.strftime("%Y-%m-%dT%H:%M:%SZ")


def ceremony(a: argparse.Namespace) -> None:
    vault = Path(a.vault) if a.vault else default_vault()
    if (vault / "vault.json").exists() or any((vault / d).exists() for d in ("root-1", "release", "trust")):
        raise SystemExit(f"{vault} already holds keys; refusing to make new ones")
    br_sign = find_br_sign(a.br_sign)
    print(f"Vault: {vault}\nbr-sign: {br_sign}")
    pw = ask_passphrase(confirm=True)
    roots = []
    for i in (1, 2, 3):
        d = vault / f"root-{i}"
        kid = keygen(br_sign, "root", d / "root.pem", d / "root.pub", pw)
        roots.append(kid)
        print(f"root-{i}   {kid}")
    rel_dir = vault / "release"
    rel_id = keygen(br_sign, "release", rel_dir / "release-1.pem", rel_dir / "release-1.pub", pw)
    print(f"release-1 {rel_id}")
    trust = vault / "trust"
    expires = months_from_now(TRUST_MONTHS)
    run([str(br_sign), "trust", "init",
         "--root", str(vault / "root-1" / "root.pub"),
         "--root", str(vault / "root-2" / "root.pub"),
         "--root", str(vault / "root-3" / "root.pub"),
         "--threshold", "2", "--release", str(rel_dir / "release-1.pub"),
         "--owner", a.owner, "--channels", "dev,stable", "--expires", expires, "--out", str(trust)])
    t1 = trust / "trust-1.json"
    for i in (1, 2):
        run([str(br_sign), "trust", "sign", "--key", str(vault / f"root-{i}" / "root.pem"), str(t1)], pw)
    run([str(br_sign), "trust", "verify", str(trust)])
    info = {
        "created": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "owner": a.owner,
        "roots": roots,
        "threshold": 2,
        "release": [{"file": "release/release-1.pem", "keyid": rel_id}],
        "trust": {"version": 1, "expires": expires, "renewBy": months_from_now(9)},
    }
    (vault / "vault.json").write_text(json.dumps(info, indent=2) + "\n", encoding="utf-8")
    print(f"\nDone. trust-1 expires {expires}; sign trust-2 by {info['trust']['renewBy']}.")
    print(f"Upload {t1} and {trust / 'trust-1.sig.json'} to the GitHub release tagged 'trust'.")
    add_pq(vault, br_sign, pw, info)
    print("Keep the passphrase somewhere safe outside OneDrive; without it the keys are useless.")


def half(p: Path) -> Path:
    """ML-DSA-65 half of key file `p` (br-sign appends .mldsa65 to the full name)."""
    return p.with_name(p.name + ".mldsa65")


def add_pq(vault: Path, br_sign: Path, pw: str, info: dict) -> None:
    """0.4.5: ML-DSA-65 halves for the three roots and the release key, then trust-pq signed by
    root-1 and root-2. Halves already made (a rerun after a failure) are kept."""
    rel_priv = vault / info["release"][-1]["file"]
    keys = [(vault / f"root-{i}" / "root.pem", vault / f"root-{i}" / "root.pub") for i in (1, 2, 3)]
    keys.append((rel_priv, rel_priv.with_suffix(".pub")))
    missing = [str(p) for pair in keys for p in pair if not p.is_file()]
    if missing:
        raise SystemExit("put these key files back in the vault first (offline copies):\n  "
                         + "\n  ".join(missing))
    trust = vault / "trust-pq"
    if (trust / "trust-1.json").exists():
        raise SystemExit(f"{trust} already holds a hybrid chain")
    for priv, pub in keys:
        if half(priv).is_file() and half(pub).is_file():
            print(f"kept      {half(priv).name} ({priv.parent.name})")
            continue
        run([str(br_sign), "pq-keygen", "--encrypt", "--private", str(priv), "--public", str(pub)], pw)
        print(f"ML-DSA-65 {half(priv).name} ({priv.parent.name})")
    expires = months_from_now(TRUST_MONTHS)
    run([str(br_sign), "trust", "init", "--pq",
         "--root", str(vault / "root-1" / "root.pub"),
         "--root", str(vault / "root-2" / "root.pub"),
         "--root", str(vault / "root-3" / "root.pub"),
         "--threshold", "2", "--release", str(keys[3][1]),
         "--owner", info["owner"], "--channels", "dev,stable", "--expires", expires, "--out", str(trust)])
    t1 = trust / "trust-1.json"
    for i in (1, 2):
        run([str(br_sign), "trust", "sign", "--key", str(vault / f"root-{i}" / "root.pem"), str(t1)], pw)
    run([str(br_sign), "trust", "verify", str(trust)])
    publish = vault / "publish"
    publish.mkdir(exist_ok=True)
    for src, dst in (("trust-1.json", "trust-pq-1.json"), ("trust-1.sig.json", "trust-pq-1.sig.json")):
        (publish / dst).write_bytes((trust / src).read_bytes())
    info["trustPq"] = {"version": 1, "expires": expires, "renewBy": months_from_now(9)}
    (vault / "vault.json").write_text(json.dumps(info, indent=2) + "\n", encoding="utf-8")
    print(f"\nHybrid chain trust-pq-1 expires {expires}; sign trust-pq-2 by {info['trustPq']['renewBy']}.")
    print(f"Upload {publish / 'trust-pq-1.json'} and {publish / 'trust-pq-1.sig.json'} to the GitHub "
          "release tagged 'trust' (next to trust-1.json; keep those).")


def ceremony_pq(a: argparse.Namespace) -> None:
    vault = Path(a.vault) if a.vault else default_vault()
    if not (vault / "vault.json").is_file():
        raise SystemExit(f"{vault} has no vault.json; run ceremony without --pq for a new vault")
    info = json.loads((vault / "vault.json").read_text(encoding="utf-8"))
    br_sign = find_br_sign(a.br_sign)
    print(f"Vault: {vault}\nbr-sign: {br_sign}")
    # The existing passphrase: br-sign pq-keygen refuses it unless it opens the P-256 key.
    add_pq(vault, br_sign, ask_passphrase(confirm=False), info)


def out_dir_of(extra: list[str]) -> Path:
    for k, v in enumerate(extra):
        if v == "--out" and k + 1 < len(extra):
            return Path(extra[k + 1]).resolve()
        if v.startswith("--out="):
            return Path(v.split("=", 1)[1]).resolve()
    return ROOT / "artifacts" / "release"


def check_passphrase(br_sign: Path | None, key: Path, trust: Path, version: str) -> str:
    """Asks for the passphrase and proves it opens the release key before any build starts."""
    for attempt in range(3):
        pw = ask_passphrase(confirm=False)
        if br_sign is None:
            return pw
        env = os.environ.copy()
        env[PASS_ENV] = pw
        r = subprocess.run([str(br_sign), "key-check", "--key", str(key), "--trust", str(trust),
                            "--version", version],
                           env=env, text=True, capture_output=True)
        if r.returncode == 0:
            print(r.stdout.strip())
            return pw
        err = (r.stderr or "").strip()
        if "unknown subcommand" in err:
            print("note: this br-sign has no key-check; the passphrase is checked when signing")
            return pw
        if PASS_ENV in os.environ or "wrong passphrase" not in err:
            raise SystemExit(err or f"key check failed ({r.returncode})")
        print(f"Wrong passphrase ({attempt + 1}/3).")
    raise SystemExit("three wrong passphrases; nothing was built")


def sign(a: argparse.Namespace, extra: list[str]) -> None:
    vault = Path(a.vault) if a.vault else default_vault()
    info = json.loads((vault / "vault.json").read_text(encoding="utf-8"))
    key = vault / info["release"][-1]["file"]
    trust = vault / "trust"
    if not key.is_file() or not (trust / "trust-1.json").is_file():
        raise SystemExit(f"{vault} has no release key or trust chain; run ceremony first")
    # 0.4.5: builds embed the hybrid chain once it exists; the classical one still signs
    # update.sig.json for 0.4.4 and older.
    classic: Path | None = None
    if (vault / "trust-pq" / "trust-1.json").is_file():
        classic, trust = trust, vault / "trust-pq"
    try:
        br_sign: Path | None = find_br_sign(a.br_sign)
    except SystemExit as e:
        if a.br_sign:
            raise
        print(f"note: {e}; the passphrase is checked when signing")
        br_sign = None
    sys.path.insert(0, str(ROOT / "Scripts"))
    import build_installer as bi
    # The key must also be allowed on this version's channel and the trust file current (M16).
    if "--dev" in extra:
        raise SystemExit("dev builds are unsigned: run Scripts/build_installer.py --dev")
    pw = check_passphrase(br_sign, key, trust, bi.read_cargo_version())
    out = out_dir_of(extra)
    if "--skip-build" in extra:
        reason = "re-sign (--skip-build given)"
    elif a.rebuild:
        reason = None
    elif a.resign:
        extra = [*extra, "--skip-build"]
        reason = "re-sign (--resign)"
    else:
        stamp = bi.read_build_stamp(out)
        inputs = bi.build_inputs_id(trust)
        version = bi.read_cargo_version()
        if inputs and stamp.get("inputs") == inputs and stamp.get("version") == version \
                and stamp.get("signedLayout") and (out / "layout").is_dir():
            extra = [*extra, "--skip-build"]
            reason = f"re-sign only: {out / 'layout'} was built from the same inputs ({version})"
        else:
            reason = None
            why = ("uncommitted changes in the build inputs" if not inputs else
                   "no build stamp" if not stamp else "build inputs changed")
            print(f"Full build: {why}.")
    if reason:
        print(reason)
    cmd = [sys.executable, str(ROOT / "Scripts" / "build_installer.py"),
           "--trust", str(trust), "--key", str(key),
           *(["--classic-trust", str(classic)] if classic else []), *extra]
    print("Signed build:", " ".join(cmd))
    run(cmd, pw)


def status(a: argparse.Namespace) -> None:
    vault = Path(a.vault) if a.vault else default_vault()
    info = json.loads((vault / "vault.json").read_text(encoding="utf-8"))
    print(json.dumps(info, indent=2))
    present = [i for i in (1, 2, 3) if (vault / f"root-{i}" / "root.pem").is_file()]
    if len(present) >= 2:
        print(f"note: {len(present)} root private keys are in this one folder; two of them can sign "
              "a trust file, so move root-2 and root-3 to separate offline copies.")
    for name, chain in (("trust", "trust"), ("trustPq", "trust-pq")):
        if name not in info:
            continue
        renew = dt.datetime.strptime(info[name]["renewBy"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)
        if dt.datetime.now(dt.timezone.utc) >= renew:
            print(f"note: time to sign the next {chain} file (see br-sign README, Trust renewal).")
    if "trustPq" not in info:
        print("note: no hybrid chain yet; run `ceremony --pq` before signing 0.4.5 or later.")
    for chain in ("trust", "trust-pq"):
        if (vault / chain).is_dir():
            run([str(find_br_sign(a.br_sign)), "trust", "verify", str(vault / chain)])


def main() -> None:
    argv = sys.argv[1:]
    extra: list[str] = []
    if "--" in argv:
        i = argv.index("--")
        argv, extra = argv[:i], argv[i + 1:]
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("ceremony")
    c.add_argument("--owner", help='"Name (@github-handle)"; required for a new vault')
    c.add_argument("--pq", action="store_true",
                   help="add ML-DSA-65 halves and the hybrid chain trust-pq to an existing vault")
    s = sub.add_parser("sign")
    st = sub.add_parser("status")
    for p in (c, s, st):
        p.add_argument("--vault", help="key folder (default %%OneDrive%%\\BetterRecall\\release-keys)")
    for p in (c, s, st):
        p.add_argument("--br-sign", help="path to br-sign.exe")
    mode = s.add_mutually_exclusive_group()
    mode.add_argument("--rebuild", action="store_true", help="always run the full build")
    mode.add_argument("--resign", action="store_true", help="re-sign the existing layout, no build")
    a = ap.parse_args(argv)
    if a.cmd == "ceremony" and a.pq:
        ceremony_pq(a)
    elif a.cmd == "ceremony":
        if not a.owner:
            ap.error("ceremony needs --owner for a new vault")
        ceremony(a)
    elif a.cmd == "sign":
        sign(a, extra)
    else:
        status(a)


if __name__ == "__main__":
    main()
