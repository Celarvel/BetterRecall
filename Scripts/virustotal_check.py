# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
"""Checks a BetterRecall release on VirusTotal before it is published.

Looks up the SHA-256 of the installer and of every PE file (.exe, .dll) in the release layout. Nothing is uploaded
unless --upload is given: an upload makes the file public on VirusTotal, so only upload the final release build.
Needs an API key: the VT_API_KEY environment variable, or else the Windows Credential Manager entry
"BetterRecall/VirusTotal" saved once with --store-key (asks for the key without echo; the key is never printed).
Run by hand at release time (docs/release-procedure.md); never from tests or CI.

usage: python Scripts/virustotal_check.py --installer PATH [--layout DIR] [--upload] [--json OUT]
       python Scripts/virustotal_check.py --store-key | --forget-key | --key-status
exit codes: 0 clean (no engine flags anything), 1 detections found, 2 unknown files left (not on VirusTotal and not
uploaded) or analysis still pending, 3 error (bad arguments, VT_API_KEY not set, missing file, --layout not a folder
or without PE files, network or parse error, quota used up)
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

API = "https://www.virustotal.com/api/v3"
PE_SUFFIXES = {".exe", ".dll"}
# Engines whose verdict blocks a release on its own (the "major engines" of the release procedure).
MAJOR = {"Microsoft", "Kaspersky", "BitDefender", "ESET-NOD32", "Avast", "AVG", "Sophos", "Symantec", "TrendMicro",
         "McAfee", "CrowdStrike", "SentinelOne", "Malwarebytes", "Google"}
UPLOAD_LIMIT = 32 * 1024 * 1024   # larger files need an upload URL first


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


class QuotaError(Exception):
    pass


CRED_TARGET = "BetterRecall/VirusTotal"


def _cred_api():
    import ctypes
    from ctypes import wintypes

    class CREDENTIAL(ctypes.Structure):
        _fields_ = [("Flags", wintypes.DWORD), ("Type", wintypes.DWORD), ("TargetName", wintypes.LPWSTR),
                    ("Comment", wintypes.LPWSTR), ("LastWritten", wintypes.FILETIME),
                    ("CredentialBlobSize", wintypes.DWORD), ("CredentialBlob", ctypes.POINTER(ctypes.c_ubyte)),
                    ("Persist", wintypes.DWORD), ("AttributeCount", wintypes.DWORD), ("Attributes", ctypes.c_void_p),
                    ("TargetAlias", wintypes.LPWSTR), ("UserName", wintypes.LPWSTR)]

    adv = ctypes.WinDLL("advapi32", use_last_error=True)
    adv.CredReadW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.POINTER(ctypes.POINTER(CREDENTIAL))]
    adv.CredWriteW.argtypes = [ctypes.POINTER(CREDENTIAL), wintypes.DWORD]
    adv.CredDeleteW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD]
    adv.CredFree.argtypes = [ctypes.c_void_p]
    return ctypes, CREDENTIAL, adv


CRED_TYPE_GENERIC, CRED_PERSIST_LOCAL_MACHINE = 1, 2


def stored_key() -> str:
    """The key saved with --store-key, or "" (also off Windows)."""
    if os.name != "nt":
        return ""
    ctypes, CREDENTIAL, adv = _cred_api()
    ptr = ctypes.POINTER(CREDENTIAL)()
    if not adv.CredReadW(CRED_TARGET, CRED_TYPE_GENERIC, 0, ctypes.byref(ptr)):
        return ""
    try:
        c = ptr.contents
        return bytes(c.CredentialBlob[:c.CredentialBlobSize]).decode("utf-16-le").strip()
    finally:
        adv.CredFree(ptr)


def store_key(key: str) -> None:
    ctypes, CREDENTIAL, adv = _cred_api()
    blob = key.encode("utf-16-le")
    buf = (ctypes.c_ubyte * len(blob)).from_buffer_copy(blob)
    c = CREDENTIAL(Type=CRED_TYPE_GENERIC, TargetName=CRED_TARGET, CredentialBlobSize=len(blob),
                   CredentialBlob=ctypes.cast(buf, ctypes.POINTER(ctypes.c_ubyte)),
                   Persist=CRED_PERSIST_LOCAL_MACHINE, UserName="api-key")
    if not adv.CredWriteW(ctypes.byref(c), 0):
        raise OSError(ctypes.get_last_error(), "CredWriteW failed")


def forget_key() -> bool:
    ctypes, _, adv = _cred_api()
    return bool(adv.CredDeleteW(CRED_TARGET, CRED_TYPE_GENERIC, 0))


def looks_like_key(key: str) -> bool:
    return len(key) == 64 and all(ch in "0123456789abcdefABCDEF" for ch in key)


def check_key(key: str) -> str:
    """'ok', 'rejected' or an error text; looks up a well-known hash (EICAR), uploads nothing."""
    eicar = "275a021bbfb6489e54d471899f7db9d1663fc695ec2fe2a2c4538aabf651fd0f"
    try:
        request("GET", f"{API}/files/{eicar}", key)
        return "ok"
    except urllib.error.HTTPError as e:
        return "rejected" if e.code in (401, 403) else f"HTTP {e.code}"
    except (urllib.error.URLError, OSError, QuotaError) as e:
        return str(e)


def request(method: str, url: str, key: str, body: bytes | None = None, ctype: str | None = None) -> dict | None:
    for _ in range(5):
        req = urllib.request.Request(url, data=body, method=method, headers={"x-apikey": key, "accept": "application/json"})
        if ctype:
            req.add_header("content-type", ctype)
        try:
            with urllib.request.urlopen(req, timeout=120) as r:
                return json.loads(r.read() or b"{}")
        except urllib.error.HTTPError as e:
            if e.code == 404:
                return None
            if e.code != 429:
                raise
        time.sleep(60)   # public API: 4 requests a minute
    raise QuotaError("VirusTotal kept answering 429 (quota used up?)")


def multipart(path: Path) -> tuple[bytes, str]:
    boundary = "----betterrecall" + hashlib.sha256(path.name.encode()).hexdigest()[:16]
    head = (f"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{path.name}\"\r\n"
            "Content-Type: application/octet-stream\r\n\r\n").encode()
    return head + path.read_bytes() + f"\r\n--{boundary}--\r\n".encode(), f"multipart/form-data; boundary={boundary}"


def upload(path: Path, key: str) -> str | None:
    url = f"{API}/files"
    if path.stat().st_size > UPLOAD_LIMIT:
        r = request("GET", f"{API}/files/upload_url", key)
        url = r["data"] if r else url
    body, ctype = multipart(path)
    r = request("POST", url, key, body, ctype)
    return r["data"]["id"] if r else None


def verdict(report: dict) -> dict:
    attrs = report["data"]["attributes"]
    results = attrs.get("last_analysis_results") or {}
    flagged = {
        name: r.get("result")
        for name, r in results.items()
        if isinstance(r, dict) and r.get("category") in ("malicious", "suspicious")
    }
    return {
        "stats": attrs.get("last_analysis_stats") or {},
        "flagged": flagged,
        "major": sorted(n for n in flagged if n in MAJOR),
        "link": f"https://www.virustotal.com/gui/file/{report['data']['id']}",
    }


def _write_json_report(json_arg: str, payload: dict) -> None:
    json_path = Path(json_arg)
    json_path.parent.mkdir(parents=True, exist_ok=True)
    json_path.write_text(json.dumps(payload, indent=2), encoding="utf-8")


def _self_test() -> None:
    import tempfile
    from unittest.mock import patch

    # S7-16 (1): null last_analysis_results must not raise AttributeError.
    v = verdict({
        "data": {
            "id": "abc",
            "attributes": {"last_analysis_results": None, "last_analysis_stats": None},
        }
    })
    assert v["flagged"] == {} and v["stats"] == {} and v["major"] == []
    assert looks_like_key("a" * 64) and not looks_like_key("a" * 63) and not looks_like_key("g" * 64)

    # S7-16 (2): duplicate SHA-256 files reuse cached lookup; --json OSError exits 3.
    scratch = Path(r"K:\scratch")
    tmp_parent = scratch if scratch.is_dir() else None
    with tempfile.TemporaryDirectory(dir=tmp_parent) as td:
        root = Path(td)
        inst = root / "setup.exe"
        inst.write_bytes(b"same-bytes")
        layout = root / "layout"
        (layout / "worker").mkdir(parents=True)
        (layout / "a.dll").write_bytes(b"same-bytes")
        (layout / "worker" / "a.dll").write_bytes(b"same-bytes")

        calls = 0
        fake_report = {
            "data": {
                "id": sha256(inst),
                "attributes": {
                    "last_analysis_stats": {"malicious": 0, "suspicious": 0},
                    "last_analysis_results": {"Microsoft": {"category": "undetected", "result": None}},
                },
            }
        }

        def fake_req(method, url, key, body=None, ctype=None):
            nonlocal calls
            calls += 1
            return fake_report

        bad_json_target = root / "dir_not_file"
        bad_json_target.mkdir()
        with patch.dict(os.environ, {"VT_API_KEY": "test-key"}), patch(__name__ + ".request", side_effect=fake_req):
            rc = main(["--installer", str(inst), "--layout", str(layout), "--json", str(bad_json_target)])
        assert rc == 3, f"expected exit 3 on --json OSError, got {rc}"
        assert calls == 1, f"expected 1 cached VT lookup, got {calls}"

        good_json = root / "nested" / "vt.json"
        with patch.dict(os.environ, {"VT_API_KEY": "test-key"}), patch(__name__ + ".request", side_effect=fake_req):
            rc = main(["--installer", str(inst), "--layout", str(layout), "--json", str(good_json)])
        assert rc == 0, f"expected exit 0, got {rc}"
        assert good_json.is_file()
    print("virustotal_check self-test ok")


class _Parser(argparse.ArgumentParser):
    """argparse exits 2 on bad arguments, which here means "unknown files"; use 3 (error) instead."""

    def error(self, message: str):
        self.print_usage(sys.stderr)
        print(f"{self.prog}: error: {message}", file=sys.stderr)
        sys.exit(3)


def main(argv: list[str] | None = None) -> int:
    ap = _Parser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--installer")
    ap.add_argument("--layout", help="release layout folder; every .exe and .dll in it is checked too")
    ap.add_argument("--upload", action="store_true", help="upload files VirusTotal does not know (makes them public)")
    ap.add_argument("--wait", type=int, default=600, help="seconds to wait for uploaded files to be analysed")
    ap.add_argument("--json", help="write the full result here")
    ap.add_argument("--self-test", action="store_true", help="run self-tests")
    ap.add_argument("--store-key", action="store_true",
                    help="ask for the API key (no echo), check it with one lookup and save it in Credential Manager")
    ap.add_argument("--forget-key", action="store_true", help="remove the saved API key")
    ap.add_argument("--key-status", action="store_true", help="say whether a key is set and whether VirusTotal accepts it")
    a = ap.parse_args(argv)
    if a.self_test:
        _self_test()
        return 0
    if a.store_key:
        import getpass
        key = getpass.getpass("VirusTotal API key (not shown): ").strip()
        if not looks_like_key(key):
            print("that does not look like a VirusTotal API key (64 hex characters); nothing saved", file=sys.stderr)
            return 3
        state = check_key(key)
        if state != "ok":
            print(f"VirusTotal did not accept the key ({state}); nothing saved", file=sys.stderr)
            return 3
        store_key(key)
        print(f"saved in Credential Manager as {CRED_TARGET}")
        return 0
    if a.forget_key:
        print("removed" if forget_key() else "no saved key")
        return 0
    env_key = os.environ.get("VT_API_KEY", "").strip()
    key = env_key or stored_key()
    if a.key_status:
        if not key:
            print("no key: run --store-key")
            return 3
        state = check_key(key)
        print(f"key from {'VT_API_KEY' if env_key else 'Credential Manager'}: {state}")
        return 0 if state == "ok" else 3
    if not a.installer:
        ap.error("the following arguments are required: --installer")
    if not key:
        print("no API key: set VT_API_KEY or run --store-key once", file=sys.stderr)
        return 3

    files = [Path(a.installer)]
    if a.layout:
        layout = Path(a.layout)
        if not layout.is_dir():
            print(f"--layout is not a folder: {layout}", file=sys.stderr)
            return 3
        pes = sorted(p for p in layout.rglob("*") if p.suffix.lower() in PE_SUFFIXES)
        if not pes:
            print(f"--layout holds no .exe or .dll files: {layout}", file=sys.stderr)
            return 3
        files += pes
    for path in files:
        if not path.is_file():
            print(f"not a file: {path}", file=sys.stderr)
            return 3
    out, unknown, pending, dirty = {}, [], [], False
    cache: dict[str, dict | None] = {}
    for path in files:
        try:
            digest = sha256(path)
            if digest in cache:
                report = cache[digest]
            else:
                report = request("GET", f"{API}/files/{digest}", key)
                if report is None and a.upload:
                    print(f"upload  {path.name}")
                    upload(path, key)
                    deadline = time.time() + a.wait
                    while report is None or not report["data"]["attributes"].get("last_analysis_results"):
                        if time.time() > deadline:
                            break
                        time.sleep(30)
                        report = request("GET", f"{API}/files/{digest}", key)
                cache[digest] = report
            if report is not None:
                v = verdict(report)
        except (urllib.error.URLError, OSError, KeyError, ValueError, TypeError, AttributeError, QuotaError) as e:
            print(f"error   {path.name}: {e}", file=sys.stderr)
            return 3
        if report is None:
            unknown.append(str(path))
            print(f"unknown {path.name} {digest}")
            continue
        # D4: no engine results yet means pending, whatever the stats say
        if not v["stats"] or not report["data"]["attributes"].get("last_analysis_results"):
            pending.append(str(path))
            print(f"pending {path.name}")
            continue
        out[str(path)] = {"sha256": digest, **v}
        dirty |= bool(v["flagged"])
        mark = "CLEAN  " if not v["flagged"] else ("BLOCK  " if v["major"] else "FLAGGED")
        print(f"{mark} {path.name} {v['stats'].get('malicious', 0)} malicious, {v['stats'].get('suspicious', 0)} suspicious {v['link']}")
        for name, res in sorted(v["flagged"].items()):
            print(f"          {name}: {res}")
    if a.json:
        try:
            _write_json_report(a.json, {"files": out, "unknown": unknown, "pending": pending})
        except OSError as e:
            print(f"error   writing {a.json}: {e}", file=sys.stderr)
            return 3
    if dirty:
        return 1
    return 2 if unknown or pending else 0


if __name__ == "__main__":
    sys.exit(main())
