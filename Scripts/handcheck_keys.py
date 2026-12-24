# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""The evaluation key that signs hand-check builds (build_installer.py --handcheck).

Its trust chain is separate from the release chain: releases do not know the key, so they refuse everything it signs.
The key exists only on the PC that made it, in %USERPROFILE%\.betterrecall-eval:
  release.pem, release.pem.mldsa65   private key, encrypted (PKCS#8) with a random passphrase
  release.pub, release.pub.mldsa65   public key
  passphrase.dpapi                   that passphrase, encrypted by Windows for this user account (DPAPI)
  trust\trust-1.json, .sig.json      public trust file, embedded in hand-check builds only

The root private key signs trust-1.json once and is deleted, so there is never a second trust file: a new key gets a new root.
Leaked or no longer needed: delete the folder, run `create` again, rebuild.

Usage:
  python Scripts/handcheck_keys.py create [--br-sign EXE]   makes the key when there is none
  python Scripts/handcheck_keys.py status [--br-sign EXE]   checks that the key opens and matches its trust file
  python Scripts/handcheck_keys.py --self-test
"""
from __future__ import annotations

import argparse
import ctypes
import os
import secrets
import shutil
import sys
from ctypes import wintypes
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_keys  # noqa: E402

FOLDER = ".betterrecall-eval"
EXPIRES_MONTHS = 120
CRYPTPROTECT_UI_FORBIDDEN = 1


def key_dir() -> Path:
    return Path(os.environ.get("USERPROFILE") or Path.home()) / FOLDER


def trust_dir() -> Path:
    return key_dir() / "trust"


def private_key() -> Path:
    return key_dir() / "release.pem"


class _Blob(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("data", ctypes.POINTER(ctypes.c_char))]


def _dpapi(name: str, data: bytes) -> bytes:
    src = _Blob(len(data), ctypes.cast(ctypes.create_string_buffer(data, len(data)), ctypes.POINTER(ctypes.c_char)))
    out = _Blob()
    fn = getattr(ctypes.WinDLL("crypt32", use_last_error=True), name)
    fn.argtypes = [ctypes.POINTER(_Blob), ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p,
                   wintypes.DWORD, ctypes.POINTER(_Blob)]
    if not fn(ctypes.byref(src), None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, ctypes.byref(out)):
        raise OSError(f"{name} failed ({ctypes.get_last_error()})")
    try:
        return ctypes.string_at(out.data, out.size)
    finally:
        free = ctypes.WinDLL("kernel32").LocalFree
        free.argtypes = [ctypes.c_void_p]
        free(ctypes.cast(out.data, ctypes.c_void_p))


def passphrase() -> str:
    d = key_dir()
    if not (d / "passphrase.dpapi").is_file() or not private_key().is_file() or not (trust_dir() / "trust-1.json").is_file():
        raise SystemExit(f"no evaluation key on this PC ({d}); hand-check builds can only be made where it is. "
                         "To make a new one: python Scripts/handcheck_keys.py create")
    try:
        return _dpapi("CryptUnprotectData", (d / "passphrase.dpapi").read_bytes()).decode("ascii")
    except OSError as e:
        raise SystemExit(f"the evaluation key in {d} belongs to another Windows account or PC ({e})") from None


def is_eval_trust(folder: Path) -> bool:
    """True when `folder` holds the evaluation chain (br-integrity src/eval.rs EVAL_OWNER)."""
    owner = (release_keys.ROOT / "rust/crates/br-integrity/src/eval.rs").read_text(encoding="utf-8").split('"')[1]
    return owner.encode() in (folder / "trust-1.json").read_bytes()


def assert_not_in(files: list[Path]) -> None:
    """A build that is not a hand-check build must not carry the evaluation trust file."""
    trust = trust_dir() / "trust-1.json"
    if trust.is_file():
        data = trust.read_bytes()
        bad = [str(p) for p in files if data in p.read_bytes()]
        if bad:
            raise SystemExit("these programs embed the evaluation trust file: " + ", ".join(bad))


def create(a: argparse.Namespace) -> None:
    d = key_dir()
    if d.exists():
        raise SystemExit(f"{d} exists already; delete it first to make a new key")
    br_sign = str(release_keys.find_br_sign(a.br_sign))
    new = d.with_name(FOLDER + ".new")
    if new.exists():
        shutil.rmtree(new)
    try:
        root_pw, pw = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
        keygen = [br_sign, "keygen", "--pq", "--encrypt"]
        release_keys.run([*keygen, "--role", "root", "--private", str(new / "root" / "root.pem"),
                          "--public", str(new / "root" / "root.pub")], root_pw, capture=True)
        key_id = release_keys.run([*keygen, "--role", "release", "--private", str(new / "release.pem"),
                                   "--public", str(new / "release.pub")], pw, capture=True)
        trust = new / "trust"
        release_keys.run([br_sign, "trust", "init", "--eval", "--pq", "--root", str(new / "root" / "root.pub"),
                          "--threshold", "1", "--release", str(new / "release.pub"),
                          "--expires", release_keys.months_from_now(EXPIRES_MONTHS), "--out", str(trust)], capture=True)
        release_keys.run([br_sign, "trust", "sign", "--key", str(new / "root" / "root.pem"),
                          str(trust / "trust-1.json")], root_pw, capture=True)
        release_keys.run([br_sign, "trust", "verify", str(trust)], capture=True)
        shutil.rmtree(new / "root")
        (new / "passphrase.dpapi").write_bytes(_dpapi("CryptProtectData", pw.encode("ascii")))
        new.rename(d)
    except BaseException:
        shutil.rmtree(new, ignore_errors=True)
        raise
    print(f"evaluation key {key_id} made in {d}")
    status(a)


def status(a: argparse.Namespace) -> None:
    br_sign = str(release_keys.find_br_sign(a.br_sign))
    pw = passphrase()
    print(release_keys.run([br_sign, "key-check", "--key", str(private_key()), "--trust", str(trust_dir())], pw,
                           capture=True))


def _self_test() -> None:
    import tempfile
    secret = secrets.token_bytes(40)
    sealed = _dpapi("CryptProtectData", secret)
    assert secret not in sealed and _dpapi("CryptUnprotectData", sealed) == secret
    before = os.environ.get("USERPROFILE")
    with tempfile.TemporaryDirectory(dir=os.environ.get("BR_TEST_TMP") or None) as td:
        os.environ["USERPROFILE"] = td
        try:
            try:
                passphrase()
                raise AssertionError("no key must be an error")
            except SystemExit as e:
                assert "no evaluation key on this PC" in str(e)
            trust = trust_dir()
            trust.mkdir(parents=True)
            (trust / "trust-1.json").write_text('{"owner":"Claude - Evaluation Build Only"}', encoding="utf-8")
            assert is_eval_trust(trust)
            prog = Path(td) / "a.exe"
            prog.write_bytes(b"MZ..clean")
            assert_not_in([prog])
            prog.write_bytes(b"MZ.." + (trust / "trust-1.json").read_bytes())
            try:
                assert_not_in([prog])
                raise AssertionError("an embedded evaluation trust file must be an error")
            except SystemExit:
                pass
            private_key().write_text("x", encoding="utf-8")
            (key_dir() / "passphrase.dpapi").write_bytes(b"from another account")
            try:
                passphrase()
                raise AssertionError("a passphrase of another account must be an error")
            except SystemExit as e:
                assert "another Windows account" in str(e)
            (trust / "trust-1.json").write_text('{"owner":"Jane Doe (@jdoe)"}', encoding="utf-8")
            assert not is_eval_trust(trust)
        finally:
            os.environ.pop("USERPROFILE")
            if before is not None:
                os.environ["USERPROFILE"] = before
    print("handcheck_keys self-test ok")


def main() -> None:
    if "--self-test" in sys.argv:
        _self_test()
        return
    ap = argparse.ArgumentParser(description="The evaluation key that signs hand-check builds.")
    ap.add_argument("command", choices=["create", "status"])
    ap.add_argument("--br-sign", default="", help="path to br-sign.exe (default: the one in CARGO_TARGET_DIR)")
    a = ap.parse_args()
    {"create": create, "status": status}[a.command](a)


if __name__ == "__main__":
    main()
