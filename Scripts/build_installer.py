# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""Build and pack the BetterRecall per-user offline installer (R6/R8/R9).

Usage:
  python Scripts/build_installer.py [--trust DIR --key private.pem [--classic-trust DIR]] [--sign] [--sign-no-timestamp] [--payload-version V] [--out DIR] [--skip-build]
  python Scripts/build_installer.py --handcheck [--out DIR] [--skip-build]
  python Scripts/build_installer.py --self-test
  python Scripts/build_installer.py --trust DIR --ci-stage layout          (CI: build, no key; then ci_release.py)

Without --trust and --key, builds an unsigned dev installer (no integrity.json, no update.json).
With --trust and --key, embeds trust-1.json + trust-1.sig.json via BR_TRUST_ROOT, signs the layout
and update manifest with --key, and ships the trust chain in the installer payload.
0.4.5: a hybrid trust chain (format 2, ECDSA P-256 + ML-DSA-65) also needs --classic-trust, the
classical chain: br-sign update then writes update.pq.sig.json (hybrid) and update.sig.json
(P-256 only, which 0.4.4 and older still read).
With --sign, Authenticode-signs BetterRecall's own binaries in the layout and the packed installer
using signtool.exe and certificate settings from the environment (BR_SIGN_THUMBPRINT or
BR_SIGN_DLIB + BR_SIGN_METADATA).
With --handcheck, builds a hand-check build: a release build signed with the evaluation key of this PC
(Scripts/handcheck_keys.py) instead of the release key. It goes to artifacts/handcheck, never updates itself, names
"Claude - Evaluation Build Only" as its signer and has no update.json. Releases refuse everything that key signs.
"""
import argparse
import hashlib
import os
import re
import shutil
import struct
import subprocess
import sys
import tomllib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_env as shared_env  # noqa: E402
import dev_build  # noqa: E402
import handcheck_keys  # noqa: E402
import release_layout  # noqa: E402
import symbolize_crash  # noqa: E402

sys.path.insert(1, str(Path(__file__).resolve().parent / "models"))
from common import GENAI_PIN_FILE, GENAI_RUNTIME  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
SETUP_EXE = "BetterRecall-Setup.exe"
VCRUNTIME_DLLS = {"vcruntime140.dll", "vcruntime140_1.dll"}
# Everything a build reads (0.4.3 re-sign only): a change here means the layout must be rebuilt.
BUILD_INPUTS = ["rust", "native", "assets", "Scripts/build_installer.py", "Scripts/dev_build.py", "Scripts/build_env.py",
                "Scripts/release_layout.py", "Scripts/native_deps.py", "Scripts/models/common.py",
                "Scripts/models/stage_genai_runtime.py", "LICENSE", "LICENSING.md", "LICENSES",
                "docs/releases", "docs/recall-gate"]
BUILD_STAMP = "build-stamp.json"
DEV_ENV = "BR_DEV_BUILD"
EVAL_ENV = dev_build.EVAL_ENV
MODELS_CATALOG = ROOT / "rust" / "crates" / "br-fetch" / "models-catalog.json"


def catalog_problems(catalog: dict) -> list[str]:
    problems = []
    for comp in catalog.get("components", []):
        cid = comp.get("id", "?")
        files = comp.get("files", [])
        for f in files:
            sha = str(f.get("sha256", ""))
            if len(sha) != 64 or sha.startswith("00000000"):
                problems.append(f"{cid}/{f.get('path', '?')}: placeholder sha256")
        total = sum(int(f.get("size", 0)) for f in files)
        if comp.get("bytes") != total:
            problems.append(f"{cid}: bytes {comp.get('bytes')} != sum of files {total}")
    return problems


def assert_catalog_released(path: Path = MODELS_CATALOG) -> None:
    import json
    problems = catalog_problems(json.loads(path.read_text(encoding="utf-8")))
    if problems:
        raise SystemExit("build_installer: models-catalog.json is not releasable (upload the models, then run "
                         "Scripts/models/model_catalog.py):\n  " + "\n  ".join(problems))


def build_inputs_id(trust_dir: Path | None) -> str | None:
    """Hash of the committed build inputs (git tree entries) plus the embedded trust-1.json.

    None when the inputs have uncommitted changes (the stamp could not describe them) or git is
    unavailable. Same inputs and same trust root -> same id -> the built layout can be re-signed
    without a rebuild.
    """
    paths = [p for p in BUILD_INPUTS if (ROOT / p).exists()]
    try:
        dirty = subprocess.run(["git", "status", "--porcelain", "--", *paths], cwd=ROOT,
                               capture_output=True, text=True, check=True).stdout.strip()
        tree = subprocess.run(["git", "ls-tree", "-r", "HEAD", "--", *paths], cwd=ROOT,
                              capture_output=True, text=True, check=True).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    if dirty:
        return None
    h = hashlib.sha256(tree.encode("utf-8"))
    if trust_dir is not None:
        h.update((trust_dir / "trust-1.json").read_bytes())
    return h.hexdigest()


def read_build_stamp(out_dir: Path) -> dict:
    try:
        import json
        return json.loads((out_dir / BUILD_STAMP).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}


def read_cargo_version(cargo_path: Path | None = None) -> str:
    path = cargo_path or (ROOT / "rust" / "Cargo.toml")
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    ver = data.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(ver, str) or not ver.strip():
        raise SystemExit(f"build_installer: [workspace.package] version not found in {path}")
    return ver.strip()


def check_version(ver: str) -> str:
    """The app version (rust/Cargo.toml [workspace.package], the single version source since 0.4.3)."""
    # Sweep 10 L15: semver compares "hotfix10" < "hotfix9" as text. Numbers inside a prerelease
    # identifier must be their own dot-separated part ("Prerelease.hotfix.10") to sort as numbers.
    pre = ver.partition("-")[2]
    if pre:
        for ident in pre.split("."):
            m = re.fullmatch(r"([A-Za-z]+)([0-9]{2,})", ident)
            if m:
                fixed = f"{m.group(1)}.{m.group(2)}"
                raise SystemExit(
                    f"build_installer: prerelease part '{ident}' in '{ver}' sorts as text "
                    f"(10 before 9); write it as '{fixed}'"
                )
    return ver


def pe_imports(data: bytes) -> list[str]:
    """Parses the PE32/PE32+ import directory and returns imported DLL names."""
    if len(data) < 0x40 or data[0:2] != b"MZ":
        raise ValueError("not a PE file (missing MZ header)")
    (e_lfanew,) = struct.unpack_from("<I", data, 0x3C)
    if e_lfanew + 24 > len(data) or data[e_lfanew : e_lfanew + 4] != b"PE\x00\x00":
        raise ValueError("not a PE file (missing PE signature)")

    num_sections = struct.unpack_from("<H", data, e_lfanew + 6)[0]
    opt_size = struct.unpack_from("<H", data, e_lfanew + 20)[0]
    opt_off = e_lfanew + 24
    if opt_off + opt_size > len(data) or opt_size < 2:
        raise ValueError("truncated PE optional header")

    magic = struct.unpack_from("<H", data, opt_off)[0]
    if magic == 0x10B:  # PE32
        dd_off = opt_off + 96
    elif magic == 0x20B:  # PE32+
        dd_off = opt_off + 112
    else:
        raise ValueError(f"unsupported PE optional header magic: 0x{magic:x}")

    if dd_off + 16 > opt_off + opt_size:
        return []
    import_rva, _import_size = struct.unpack_from("<II", data, dd_off + 8)
    if import_rva == 0:
        return []

    sec_off = opt_off + opt_size
    sections: list[tuple[int, int, int, int]] = []
    for i in range(num_sections):
        off = sec_off + i * 40
        if off + 40 > len(data):
            raise ValueError("truncated PE section table")
        vsize, va, raw_size, raw_ptr = struct.unpack_from("<IIII", data, off + 8)
        sections.append((va, max(vsize, raw_size), raw_ptr, raw_size))

    def rva_to_offset(rva: int) -> int | None:
        for va, span, raw_ptr, raw_size in sections:
            if va <= rva < va + span:
                delta = rva - va
                if delta < raw_size:
                    return raw_ptr + delta
                return None
        return None

    desc_off = rva_to_offset(import_rva)
    if desc_off is None:
        raise ValueError(f"import directory RVA 0x{import_rva:x} not mapped in any section")

    dlls: list[str] = []
    while desc_off + 20 <= len(data):
        orig_thunk, _ts, _fwd, name_rva, first_thunk = struct.unpack_from("<IIIII", data, desc_off)
        if orig_thunk == 0 and name_rva == 0 and first_thunk == 0:
            break
        if name_rva != 0:
            name_off = rva_to_offset(name_rva)
            if name_off is not None:
                end = data.find(b"\x00", name_off)
                if end != -1:
                    dlls.append(data[name_off:end].decode("ascii", errors="replace"))
        desc_off += 20
    return dlls


def pe_imports_file(path: Path) -> list[str]:
    return pe_imports(path.read_bytes())


def assert_no_vcruntime(path: Path) -> list[str]:
    dlls = pe_imports_file(path)
    bad = [d for d in dlls if d.lower() in VCRUNTIME_DLLS]
    if bad:
        raise SystemExit(
            f"build_installer: {path} unexpectedly imports VC++ runtime DLL(s): {', '.join(bad)} "
            "(expected static CRT)"
        )
    return dlls


def pe_checksum_and_security_dir(data: bytes) -> tuple[int, int, int] | None:
    """(CheckSum, security directory offset, size) of a PE image, or None when it is not a PE."""
    if len(data) < 0x40 or data[:2] != b"MZ":
        return None
    e_lfanew = int.from_bytes(data[0x3C:0x40], "little")
    if e_lfanew + 24 > len(data) or data[e_lfanew:e_lfanew + 4] != b"PE\0\0":
        return None
    opt = e_lfanew + 24
    magic = int.from_bytes(data[opt:opt + 2], "little")
    dirs = opt + (96 if magic == 0x10B else 112)
    if dirs + 5 * 8 > len(data):
        return None
    checksum = int.from_bytes(data[opt + 64:opt + 68], "little")
    sec = dirs + 4 * 8
    return (checksum, int.from_bytes(data[sec:sec + 4], "little"), int.from_bytes(data[sec + 4:sec + 8], "little"))


def assert_unsigned_stub_header(path: Path) -> None:
    """The installed BetterRecall-Setup.exe is the stub with CheckSum and the security directory
    zeroed (br-installer copy_stub_exe); integrity.json hashes the stub as built. Both only match
    when the built stub already has CheckSum 0 and no certificate table (checkpoint 5 C5)."""
    info = pe_checksum_and_security_dir(path.read_bytes())
    if info is None:
        raise SystemExit(f"build_installer: {path} is not a PE image")
    checksum, sec_off, sec_size = info
    if checksum != 0 or sec_off != 0 or sec_size != 0:
        raise SystemExit(
            f"build_installer: {path} must be built with CheckSum 0 and no certificate table "
            f"(found CheckSum {checksum:#x}, security directory {sec_off:#x}+{sec_size:#x}); "
            "the installed setup copy would not match integrity.json"
        )


# Rust programs that run the release integrity check and so must embed the release key (R9).
KEYED_LAYOUT_EXES = (
    "BetterRecall.Agent.exe",
    "betterrecall.exe",
    "betterrecall-mcp.exe",
    "worker/BetterRecall.Worker.exe",
    "ui/BetterRecall.UI.exe",
)


def trust_format(trust_dir: Path) -> int:
    """`format` of trust_dir/trust-1.json: 1 classical, 2 hybrid (0.4.5)."""
    import json
    return int(json.loads((trust_dir / "trust-1.json").read_text(encoding="utf-8")).get("format", 1))


def embeds_trust(data: bytes, trust_v1_bytes: bytes) -> bool:
    """True when the exact trust-1.json bytes occur in `data` (br-integrity embeds them verbatim)."""
    return bool(trust_v1_bytes) and trust_v1_bytes in data


def assert_exes_embed_trust(paths: list[Path], trust_dir: Path) -> None:
    """Sweep 9 F5 / K2: a signed build (also with --skip-build) refuses to pack programs built without
    the embedded trust-1.json root, which would skip every integrity and update check."""
    trust_v1 = trust_dir / "trust-1.json"
    trust_bytes = trust_v1.read_bytes()
    if not trust_bytes:
        raise SystemExit(f"build_installer: {trust_v1} is empty")
    missing = [str(p) for p in paths if not p.is_file() or not embeds_trust(p.read_bytes(), trust_bytes)]
    if missing:
        raise SystemExit(
            "build_installer: these programs do not embed --trust trust-1.json (rebuild without --skip-build):\n  "
            + "\n  ".join(missing)
        )


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(1024 * 1024):
            h.update(chunk)
    return h.hexdigest()


def run(cmd: list[str], env: dict[str, str], cwd: Path = ROOT) -> None:
    print(">", " ".join(cmd), flush=True)
    r = subprocess.run(cmd, cwd=cwd, env=env)
    if r.returncode != 0:
        raise SystemExit(f"build_installer: command failed ({r.returncode}): {' '.join(cmd)}")


DEFAULT_TIMESTAMP_URL = "http://timestamp.acs.microsoft.com"


def find_signtool(env: dict[str, str]) -> Path:
    override = env.get("BR_SIGNTOOL", "").strip()
    if override:
        p = Path(override)
        if not p.is_file():
            raise SystemExit(f"build_installer: BR_SIGNTOOL not found: {p}")
        return p

    pf86 = Path(env.get("ProgramFiles(x86)", r"C:\Program Files (x86)"))
    kits_bin = pf86 / "Windows Kits" / "10" / "bin"
    if kits_bin.is_dir():
        cands = sorted(
            kits_bin.glob("*/x64/signtool.exe"),
            key=lambda p: [int(x) if x.isdigit() else 0 for x in p.parent.parent.name.split(".")],
        )
        if cands:
            return cands[-1]

    on_path = shutil.which("signtool.exe")
    if on_path:
        return Path(on_path)

    raise SystemExit(
        "build_installer: signtool.exe not found under Windows Kits\\10\\bin\\*\\x64\\ "
        "(install the Windows SDK or set BR_SIGNTOOL)"
    )


def signtool_sign_args(env: dict[str, str], no_timestamp: bool) -> list[str]:
    thumb = env.get("BR_SIGN_THUMBPRINT", "").strip()
    dlib = env.get("BR_SIGN_DLIB", "").strip()
    dmdf = env.get("BR_SIGN_METADATA", "").strip()

    if thumb and (dlib or dmdf):
        raise SystemExit(
            "build_installer: set either BR_SIGN_THUMBPRINT or BR_SIGN_DLIB+BR_SIGN_METADATA, not both"
        )
    if thumb:
        args = ["sign", "/fd", "SHA256", "/sha1", thumb]
    elif dlib or dmdf:
        if not (dlib and dmdf):
            raise SystemExit(
                "build_installer: BR_SIGN_DLIB and BR_SIGN_METADATA must both be set for Azure Trusted Signing"
            )
        args = ["sign", "/fd", "SHA256", "/dlib", dlib, "/dmdf", dmdf]
    else:
        raise SystemExit(
            "build_installer: --sign requires BR_SIGN_THUMBPRINT or BR_SIGN_DLIB + BR_SIGN_METADATA"
        )

    if not no_timestamp:
        ts_url = env.get("BR_SIGN_TIMESTAMP", "").strip() or DEFAULT_TIMESTAMP_URL
        args += ["/tr", ts_url, "/td", "SHA256"]
    return args


def is_authenticode_signed(signtool: Path, path: Path, env: dict[str, str]) -> bool:
    r = subprocess.run(
        [str(signtool), "verify", "/pa", str(path)],
        env=_without_passphrase(env),
        capture_output=True,
    )
    return r.returncode == 0


def sign_layout_binaries(
    signtool: Path,
    sign_args: list[str],
    layout_dir: Path,
    env: dict[str, str],
) -> list[Path]:
    """Authenticode-signs BetterRecall's own .exe/.dll files in layout_dir.

    Skips third-party binaries already signed by their vendor (signtool verify /pa passes)
    and skips BetterRecall-Setup.exe (the stub copy must remain unsigned so copy_stub_exe
    matches integrity.json).
    """
    signed_files: list[Path] = []
    for p in sorted(layout_dir.rglob("*")):
        if not p.is_file():
            continue
        if p.suffix.lower() not in {".exe", ".dll"}:
            continue
        if p.name.lower() == SETUP_EXE.lower():
            continue
        if is_authenticode_signed(signtool, p, env):
            continue
        # Sweep 12 Ec1 (recheck): signtool and a signing DLIB never see the key passphrase.
        run([str(signtool), *sign_args, str(p)], _without_passphrase(env))
        signed_files.append(p.relative_to(layout_dir))
    return signed_files


def crt_static_target_dir(env: dict[str, str]) -> Path:
    base = Path(env["CARGO_TARGET_DIR"]) if env.get("CARGO_TARGET_DIR") else (ROOT / "artifacts" / "cargo")
    return base.resolve() / "crt-static"


def _make_synthetic_pe(dll_names: list[str]) -> bytes:
    """Builds a minimal PE32+ image with one .rdata section containing an import table."""
    buf = bytearray(0x400)
    buf[0:2] = b"MZ"
    e_lfanew = 0x40
    struct.pack_into("<I", buf, 0x3C, e_lfanew)
    buf[e_lfanew : e_lfanew + 4] = b"PE\x00\x00"
    # COFF header: AMD64, 1 section, 240-byte optional header
    struct.pack_into("<HHIIIHH", buf, e_lfanew + 4, 0x8664, 1, 0, 0, 0, 240, 0x0022)
    opt_off = e_lfanew + 24
    struct.pack_into("<H", buf, opt_off, 0x20B)  # PE32+
    struct.pack_into("<I", buf, opt_off + 108, 16)  # NumberOfRvaAndSizes
    struct.pack_into("<II", buf, opt_off + 120, 0x2000, (len(dll_names) + 1) * 20)
    # Section header .rdata at opt_off + 240
    sec_off = opt_off + 240
    buf[sec_off : sec_off + 8] = b".rdata\x00\x00"
    struct.pack_into("<IIII", buf, sec_off + 8, 0x200, 0x2000, 0x200, 0x200)
    # Import descriptors at file offset 0x200 (RVA 0x2000); names at +0x100 (RVA 0x2100)
    str_pos = 0x300
    for idx, name in enumerate(dll_names):
        name_rva = 0x2000 + (str_pos - 0x200)
        struct.pack_into("<IIIII", buf, 0x200 + idx * 20, 0, 0, 0, name_rva, 0)
        raw = name.encode("ascii") + b"\x00"
        buf[str_pos : str_pos + len(raw)] = raw
        str_pos += len(raw)
    return bytes(buf)


def _self_test() -> None:
    # 1. Version check on this repo; a numbered prerelease part glued to letters is refused (L15).
    cargo_ver = read_cargo_version()
    assert check_version(cargo_ver) == cargo_ver
    assert check_version("0.4.3-Prerelease.hotfix.10") == "0.4.3-Prerelease.hotfix.10"
    try:
        check_version("0.4.3-Prerelease.hotfix10")
        raise AssertionError("check_version must refuse hotfix10")
    except SystemExit:
        pass

    # 2. PE import parser on a synthetic PE32+ image.
    pe_bad = _make_synthetic_pe(["KERNEL32.dll", "VCRUNTIME140.dll"])
    assert pe_imports(pe_bad) == ["KERNEL32.dll", "VCRUNTIME140.dll"]
    pe_ok = _make_synthetic_pe(["KERNEL32.dll", "ADVAPI32.dll"])
    assert pe_imports(pe_ok) == ["KERNEL32.dll", "ADVAPI32.dll"]

    # 3. PE import parser on the running Python executable itself.
    py_imports = pe_imports_file(Path(sys.executable))
    assert isinstance(py_imports, list) and all(isinstance(d, str) for d in py_imports)
    # 4. Stub header guard: the synthetic PE has CheckSum 0 and no security directory.
    assert pe_checksum_and_security_dir(pe_ok)[0] == 0
    assert pe_checksum_and_security_dir(b"not a pe") is None

    # 5. Unsigned builds strip ambient trust/release-key vars (S7-12).
    cleaned = _strip_trust_root_env({
        "PATH": "x",
        "BR_TRUST_ROOT": "trust-dir",
        "BR_RELEASE_PUBKEY": "a.pem",
        "BETTERRECALLRELEASEPUBKEY": "a.pem",
        "BetterRecallReleasePubKey": "a.pem",
        "BR_EVAL_BUILD": "1",
    })
    assert list(cleaned.keys()) == ["PATH"]

    # 6. Sweep 9 F5 / K2: embedded trust-1.json detection.
    trust_v1 = b'{"expires":"2030-01-01T00:00:00Z","format":1,"version":1}\n'
    assert embeds_trust(b"MZ.." + trust_v1 + b"..tail", trust_v1)
    assert not embeds_trust(b"MZ..no-trust..", trust_v1)
    assert not embeds_trust(b"anything", b"")
    assert _without_passphrase({"PATH": "x", "br_sign_passphrase": "p"}) == {"PATH": "x"}

    # 7. 0.4.5: trust format detection.
    import tempfile
    with tempfile.TemporaryDirectory(dir=os.environ.get("BR_TEST_TMP") or None) as td:
        d = Path(td)
        (d / "trust-1.json").write_text('{"format":2,"version":1}', encoding="utf-8")
        assert trust_format(d) == 2
        (d / "trust-1.json").write_text('{"version":1}', encoding="utf-8")
        assert trust_format(d) == 1

    # s21 I11: an unsigned test build replaced the signed Setup next to its update.json under the same name.
    assert len({default_out_dir(d, s) for d, s in ((True, False), (False, True), (False, False))}) == 3
    assert default_out_dir(False, True) == ROOT / "artifacts" / "release"
    with tempfile.TemporaryDirectory(dir=os.environ.get("BR_TEST_TMP") or None) as td:
        d = Path(td)
        assert out_dir_problem(d, False, "0.0.1") == "" and out_dir_problem(d, True, "") == ""
        assert out_dir_problem(d, True, "0.0.1"), "s21 I11: a signed build took a test version"
        (d / "update.json").write_text("{}", encoding="utf-8")
        assert out_dir_problem(d, False, "") and out_dir_problem(d, True, "") == ""

    # A hand-check build next to a release would be published by mistake or replace its Setup.
    art = ROOT / "artifacts"
    assert default_out_dir(False, True, True) == art / "handcheck"
    for d in (art / "release", art / "release" / "x", art / "release-dev", art / "dev"):
        assert out_dir_problem(d, True, "", True), d
    assert out_dir_problem(art / "handcheck", True, "", True) == ""
    assert out_dir_problem(art / "handcheck", True, "")
    with tempfile.TemporaryDirectory(dir=os.environ.get("BR_TEST_TMP") or None) as td:
        assert out_dir_problem(Path(td), True, "", True) == ""
        (Path(td) / "update.json").write_text("{}", encoding="utf-8")
        assert out_dir_problem(Path(td), True, "", True)

    # D-21 review: --skip-build of a release copied the evaluation MCP program left in the shared folder into its layout.
    for env in ({}, {"CARGO_TARGET_DIR": r"C:\t\cargo"}):
        own = {"CARGO_TARGET_DIR": str(handcheck_target_dir(env))}
        assert not crt_static_target_dir(own).is_relative_to(dev_build.cargo_target_dir(env)), own

    good = {"components": [{"id": "a", "bytes": 3, "files": [
        {"path": "x", "size": 1, "sha256": "ab" * 32}, {"path": "y", "size": 2, "sha256": "cd" * 32}]}]}
    assert catalog_problems(good) == []
    bad = {"components": [{"id": "w", "bytes": 9, "files": [{"path": "m", "size": 1, "sha256": "0" * 64}]}]}
    assert catalog_problems(bad) == ["w/m: placeholder sha256", "w: bytes 9 != sum of files 1"]
    assert "LICENSE" in BUILD_INPUTS and "docs/releases" in BUILD_INPUTS
    assert {"Scripts/models/common.py", "Scripts/models/stage_genai_runtime.py"} <= set(BUILD_INPUTS), \
        "s20 C5: a new GenAI pin must force a full build"
    missing_inputs = [p for p in BUILD_INPUTS if not (ROOT / p).exists()]
    assert not missing_inputs, missing_inputs
    with tempfile.TemporaryDirectory(dir=os.environ.get("BR_TEST_TMP") or None) as td:
        d = Path(td)
        assert "missing" in genai_stage_problem(d, "ab")
        for n in GENAI_LAYOUT_DLLS:
            (d / n).write_bytes(b"")
        assert genai_stage_problem(d, "ab"), "s20 C5: staged DLLs of unknown origin were accepted"
        (d / GENAI_PIN_FILE).write_text("cd\n", encoding="utf-8")
        assert genai_stage_problem(d, "ab"), "s20 C5: staged DLLs of an older pin were accepted"
        (d / GENAI_PIN_FILE).write_text("ab\n", encoding="utf-8")
        assert genai_stage_problem(d, "ab") == ""

    with tempfile.TemporaryDirectory(dir=os.environ.get("BR_TEST_TMP") or None) as td:
        d = Path(td)
        import uuid
        guid, other = uuid.uuid4(), uuid.uuid4()
        (d / "a.exe").write_bytes(b"MZ..RSDS" + guid.bytes_le + b"\x01\0\0\0C:\\x\\a_b.pdb\0")
        for sub, g in (("old", other), ("new", guid)):
            (d / sub).mkdir()
            _write_test_pdb(d / sub / "a_b.pdb", g)
        collect_symbols({"A.exe": d / "a.exe"}, [d / "old", d / "new"], d / "symbols")
        assert symbolize_crash.pdb_guid(d / "symbols" / "a_b.pdb") == guid, "s20 C18: the PDB of another build was kept"
        assert symbolize_crash.find_pdb(d / "symbols" / "A.exe", [d / "symbols"]) == d / "symbols" / "a_b.pdb"
        try:
            collect_symbols({"A.exe": d / "a.exe"}, [d / "old"], d / "symbols")
        except SystemExit:
            pass
        else:
            raise AssertionError("s20 C18: a release build without the matching PDB was accepted")
    print("build_installer self-test ok")


def _write_test_pdb(path: Path, guid) -> None:
    bs = 512
    head = bytearray(bs)
    head[:32] = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0"
    head[32:36], head[44:48], head[52:56] = (n.to_bytes(4, "little") for n in (bs, 20, 1))
    blocks = [bytes(head), (2).to_bytes(4, "little"),
              b"".join(n.to_bytes(4, "little") for n in (2, 0, 28, 3, 0)), bytes(12) + guid.bytes_le]
    path.write_bytes(b"".join(b.ljust(bs, b"\0") for b in blocks))


def collect_symbols(exes: dict[str, Path], pdb_dirs: list[Path], dest: Path) -> None:
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)
    for name, exe in exes.items():
        found = symbolize_crash.codeview(exe)
        if found is None:
            raise SystemExit(f"build_installer: {exe} names no PDB")
        guid, _, pdb_name = found
        pdb = next((d / pdb_name for d in pdb_dirs
                    if (d / pdb_name).is_file() and symbolize_crash.pdb_guid(d / pdb_name) == guid), None)
        if pdb is None:
            raise SystemExit(f"build_installer: no {pdb_name} with GUID {guid} (for {name}) in "
                             + ", ".join(map(str, pdb_dirs)))
        shutil.copy2(exe, dest / name)
        shutil.copy2(pdb, dest / pdb_name)


def _without_passphrase(env: dict[str, str]) -> dict[str, str]:
    return {k: v for k, v in env.items() if k.upper() != "BR_SIGN_PASSPHRASE"}


def _strip_trust_root_env(env: dict[str, str]) -> dict[str, str]:
    targets = {"BR_TRUST_ROOT", "BR_RELEASE_PUBKEY", "BETTERRECALLRELEASEPUBKEY", DEV_ENV, EVAL_ENV}
    return {k: v for k, v in env.items() if k.upper() not in targets}


def default_out_dir(dev: bool, signed: bool, handcheck: bool = False) -> Path:
    return ROOT / "artifacts" / ("handcheck" if handcheck else "release-dev" if dev else "release" if signed else "release-unsigned")


def handcheck_target_dir(env: dict[str, str]) -> Path:
    """Own cargo folder: a release build or re-sign never finds a program built for a hand-check build."""
    target = dev_build.cargo_target_dir(env)
    return target.with_name(target.name + "-handcheck")


def out_dir_problem(out_dir: Path, signed: bool, payload_version: str, handcheck: bool = False) -> str:
    top = out_dir.relative_to(ROOT / "artifacts").parts[:1] if out_dir.is_relative_to(ROOT / "artifacts") else ()
    if handcheck and (top and top[0].lower() != "handcheck" or any(out_dir.glob("update*.json"))):
        return f"{out_dir} is not for hand-check builds, use artifacts/handcheck or a folder outside artifacts"
    if not handcheck and top and top[0].lower() == "handcheck":
        return f"{out_dir} is for --handcheck builds"
    if signed and payload_version:
        return "--payload-version is for unsigned test builds only"
    if not signed and any(out_dir.glob("update*.json")):
        return f"{out_dir} holds a signed release (update.json); an unsigned build must not replace its Setup, use another --out"
    return ""


def genai_stage_problem(staged: Path, want: str) -> str:
    missing = [n for n in GENAI_LAYOUT_DLLS if not (staged / n).is_file()]
    if missing:
        return ", ".join(missing) + f" missing in {staged}"
    pin = staged / GENAI_PIN_FILE
    if not pin.is_file() or pin.read_text(encoding="utf-8").strip() != want:
        return f"{staged} was not staged from the version pinned in Scripts/models/common.py"
    return ""


GENAI_LAYOUT_DLLS = ("openvino_genai_c.dll", "openvino_genai.dll", "openvino_tokenizers.dll")


def main() -> None:
    ap = argparse.ArgumentParser(description="Build and pack the BetterRecall offline installer.")
    ap.add_argument("--trust", default="", help="trust chain folder holding trust-1.json and trust-1.sig.json (requires --key)")
    ap.add_argument("--key", default="", help="ECDSA P-256 release private key PEM (requires --trust)")
    ap.add_argument("--classic-trust", default="",
                    help="classical trust chain folder; required when --trust is a hybrid (format 2) chain")
    ap.add_argument("--sign", action="store_true", help="Authenticode-sign binaries and packed installer via signtool")
    ap.add_argument(
        "--sign-no-timestamp",
        action="store_true",
        help="omit /tr and /td timestamp flags when --sign is used (offline sandbox tests)",
    )
    ap.add_argument("--payload-version", default="", help="override version written to setup.json (test only)")
    ap.add_argument("--out", default="", help="output folder (default: artifacts/release, artifacts/release-unsigned without --trust, artifacts/release-dev with --dev)")
    ap.add_argument("--dev", action="store_true",
                    help="unsigned dev build: Developer Mode on, Debug logs, own windows captured; "
                         "-dev file names")
    ap.add_argument("--handcheck", action="store_true",
                    help="hand-check build signed with this PC's evaluation key; never a release")
    ap.add_argument("--skip-build", action="store_true", help="skip dev_build.py and static-CRT cargo builds")
    ap.add_argument("--self-test", action="store_true", help="run PE parser and version-check self-tests")
    ap.add_argument("--ci-stage", choices=("layout",), default="",
                    help="CI release build without the release key (docs/ci-release-pipeline.md): builds and checks "
                         "the layout with --trust embedded, copies br-sign.exe and the stub to tools/ and the "
                         "exes with their PDBs to symbols/; "
                         "Scripts/ci_release.py does the rest")
    ap.add_argument("--allow-no-whisper", action="store_true",
                    help="unsigned builds only: pack without the OpenVINO GenAI runtime (transcription will not work)")
    a = ap.parse_args()

    if a.self_test:
        _self_test()
        return

    if a.allow_no_whisper and (a.trust or a.key or a.sign):
        raise SystemExit("build_installer: --allow-no-whisper is for unsigned builds only")
    if a.dev and (a.trust or a.key or a.sign):
        raise SystemExit("build_installer: --dev builds are unsigned; drop --trust, --key and --sign")
    if a.handcheck:
        if a.dev or a.trust or a.key or a.classic_trust or a.sign or a.payload_version or a.allow_no_whisper or a.ci_stage:
            raise SystemExit("build_installer: --handcheck uses the evaluation key and the release settings; "
                             "it only goes with --out and --skip-build")
        eval_passphrase = handcheck_keys.passphrase()
        a.trust, a.key = str(handcheck_keys.trust_dir()), str(handcheck_keys.private_key())
    if a.ci_stage:
        if a.key or a.dev or a.sign or not a.trust:
            raise SystemExit("build_installer: --ci-stage needs --trust and takes no --key, --dev or --sign")
    elif bool(a.trust) != bool(a.key):
        raise SystemExit("build_installer: --trust and --key must be provided together")

    unstaged = genai_stage_problem(ROOT / "artifacts" / "native" / "openvino-genai", GENAI_RUNTIME["sha256"])
    if unstaged and not a.allow_no_whisper and not a.skip_build:
        raise SystemExit(f"build_installer: OpenVINO GenAI runtime not staged ({unstaged}); "
                         "run Scripts/models/stage_genai_runtime.py first, "
                         "or pass --allow-no-whisper for an unsigned test build without transcription")
    signed = bool(a.trust)
    trust_dir = Path(a.trust).resolve() if signed else None
    key_path = Path(a.key).resolve() if a.key else None
    if signed:
        assert trust_dir is not None
        if not (trust_dir / "trust-1.json").is_file() or not (trust_dir / "trust-1.sig.json").is_file():
            raise SystemExit(
                f"build_installer: --trust must contain trust-1.json and trust-1.sig.json: {trust_dir}"
            )
        if key_path is not None and not key_path.is_file():
            raise SystemExit(f"build_installer: --key not found: {key_path}")
        if not a.handcheck and handcheck_keys.is_eval_trust(trust_dir):
            raise SystemExit("build_installer: --trust is the evaluation chain; use --handcheck")
    classic_dir = Path(a.classic_trust).resolve() if a.classic_trust else None
    if signed and trust_dir is not None:
        hybrid = trust_format(trust_dir) >= 2
        if hybrid and classic_dir is None and not a.handcheck and not a.ci_stage:
            raise SystemExit("build_installer: --trust is a hybrid chain; pass --classic-trust (the "
                             "classical chain) so 0.4.4 and older still get a signature they read")
        if not hybrid and classic_dir is not None:
            raise SystemExit("build_installer: --classic-trust only goes with a hybrid --trust chain")
        if classic_dir is not None and trust_format(classic_dir) != 1:
            raise SystemExit(f"build_installer: --classic-trust is not a classical chain: {classic_dir}")
    elif classic_dir is not None:
        raise SystemExit("build_installer: --classic-trust needs --trust and --key")
    if signed:
        assert_catalog_released()
    else:
        print("build_installer: building UNSIGNED dev installer (no --trust/--key supplied)", flush=True)

    app_version = check_version(read_cargo_version())
    payload_version = a.payload_version.strip() or app_version

    out_dir = Path(a.out).resolve() if a.out else default_out_dir(a.dev, signed, a.handcheck)
    problem = out_dir_problem(out_dir, signed, a.payload_version.strip(), a.handcheck)
    if problem:
        raise SystemExit(f"build_installer: {problem}")
    layout_dir = out_dir / "layout"
    out_dir.mkdir(parents=True, exist_ok=True)

    env = _strip_trust_root_env(os.environ.copy())
    if a.dev:
        env[DEV_ENV] = "1"
        env["CARGO_TARGET_DIR"] = str(shared_env.target_dir(env=env))
        print("build_installer: DEV build (Developer Mode on, Debug logs, own windows captured)", flush=True)
    if a.handcheck:
        env["CARGO_TARGET_DIR"] = str(handcheck_target_dir(env))
        env[handcheck_keys.release_keys.PASS_ENV] = eval_passphrase
        print("build_installer: HAND-CHECK build (evaluation key, no updates, not a release)", flush=True)
    signtool: Path | None = None
    sign_args: list[str] = []
    if a.sign:
        signtool = find_signtool(env)
        sign_args = signtool_sign_args(env, a.sign_no_timestamp)

    static_target = crt_static_target_dir(env)
    static_release = static_target / "release"
    installer_stub = static_release / "br-installer.exe"
    sign_exe = static_release / "br-sign.exe"
    static_mcp_exe = static_release / "betterrecall-mcp.exe"

    if not a.skip_build:
        (out_dir / BUILD_STAMP).unlink(missing_ok=True)
        if layout_dir.exists():
            shutil.rmtree(layout_dir)
        dev_cmd = [sys.executable, str(ROOT / "Scripts" / "dev_build.py"), "--release", "--out", str(layout_dir)]
        if signed and trust_dir is not None:
            dev_cmd += ["--trust-root", str(trust_dir)]
        if a.handcheck:
            dev_cmd.append("--handcheck")
        # Sweep 12 Ec1: the release-key passphrase (release_keys.py) is for br-sign only; build
        # scripts and proc macros of every crate run under these builds and must not see it.
        build_env = _without_passphrase(env)
        run(dev_cmd, build_env)

        if not shutil.which("cargo"):
            raise SystemExit("build_installer: cargo not found on PATH")
        static_env = _strip_trust_root_env(build_env.copy())
        if a.dev:
            static_env[DEV_ENV] = "1"
        existing_flags = static_env.get("RUSTFLAGS", "").strip()
        static_env["RUSTFLAGS"] = (existing_flags + " -C target-feature=+crt-static").strip()
        if signed and trust_dir is not None:
            static_env["BR_TRUST_ROOT"] = str(trust_dir)
        if a.handcheck:
            static_env[EVAL_ENV] = "1"
        if not a.dev:
            static_env = shared_env.shipped_env(static_env, dev_build.cargo_target_dir(env))
        run(
            [
                "cargo",
                "build",
                "--release",
                "-p",
                "br-installer",
                "-p",
                "br-sign",
                "-p",
                "br-mcp",
                "-j",
                dev_build.build_jobs(),
                "--target-dir",
                str(static_target),
            ],
            static_env,
            cwd=ROOT / "rust",
        )

    for required in (installer_stub, sign_exe, static_mcp_exe):
        if not required.is_file():
            raise SystemExit(f"build_installer: expected binary not found: {required}")
    if not layout_dir.is_dir():
        raise SystemExit(f"build_installer: layout folder not found: {layout_dir}")

    # Sweep 12 Ec3 + 0.6.0 Optiplex soak: every build must carry the Whisper runtime (OpenVINO GenAI);
    # without it transcription fails on every PC ("OpenVINO GenAI runtime not found").
    missing_genai = [n for n in GENAI_LAYOUT_DLLS if not (layout_dir / "worker" / n).is_file()]
    if missing_genai and not a.allow_no_whisper:
        raise SystemExit("build_installer: worker/" + ", worker/".join(missing_genai) + " missing from the layout; run "
                         "Scripts/models/stage_genai_runtime.py (stages artifacts/native/openvino-genai), then rebuild. "
                         "Unsigned test builds can pass --allow-no-whisper to skip transcription.")
    if missing_genai:
        print("build_installer: WARNING: no OpenVINO GenAI runtime in this build; transcription will fail", flush=True)
    layout_mcp = layout_dir / "betterrecall-mcp.exe"
    shutil.copy2(static_mcp_exe, layout_mcp)

    # Plan 0.4.2 item 3: the installer's feature tour (tour.json + GIFs) ships in the payload.
    tour_src = ROOT / "assets" / "tour"
    if tour_src.is_dir():
        tour_dst = layout_dir / "tour"
        if tour_dst.exists():
            shutil.rmtree(tour_dst)
        shutil.copytree(tour_src, tour_dst, ignore=shutil.ignore_patterns("README.md"))
        tour_bytes = sum(p.stat().st_size for p in tour_dst.rglob("*") if p.is_file())
        if tour_bytes > 6 * 1024 * 1024:
            raise SystemExit(f"build_installer: tour assets are {tour_bytes} bytes (limit 6 MB)")

    if signed and trust_dir is not None:
        assert_exes_embed_trust(
            [layout_dir / rel for rel in KEYED_LAYOUT_EXES] + [installer_stub], trust_dir
        )

    if not a.handcheck:
        handcheck_keys.assert_not_in([installer_stub, *dev_build.program_files(layout_dir)])
    if not a.dev:
        shared_env.assert_no_build_paths([installer_stub, *dev_build.program_files(layout_dir)],
                                         dev_build.cargo_target_dir(env))
    assert_no_vcruntime(installer_stub)
    assert_no_vcruntime(layout_mcp)
    assert_unsigned_stub_header(installer_stub)

    if a.skip_build:
        # Sweep 10 M19: never pack an old layout under a new version (clients would reinstall it
        # again and again). The stamp written by the full build names the version it built.
        stamp = read_build_stamp(out_dir)
        built = stamp.get("version")
        if built != app_version:
            raise SystemExit(
                f"build_installer: --skip-build: {layout_dir} was built for {built or 'an unknown version'}, "
                f"not {app_version}; run a full build"
            )
        if bool(stamp.get("dev")) != a.dev or bool(stamp.get("handcheck")) != a.handcheck:
            kind = "a dev" if stamp.get("dev") else "a hand-check" if stamp.get("handcheck") else "a release"
            raise SystemExit(f"build_installer: --skip-build: {layout_dir} is {kind} build; run a full build")
    else:
        # The layout is complete: a later run with the same inputs may re-sign it (--skip-build),
        # even if signing below fails (a mistyped passphrase).
        import json
        stamp = {"inputs": build_inputs_id(trust_dir), "version": app_version, "signedLayout": signed,
                 "dev": a.dev, "handcheck": a.handcheck}
        (out_dir / BUILD_STAMP).write_text(json.dumps(stamp, indent=1) + "\n", encoding="utf-8")

    if a.ci_stage == "layout":
        tools = out_dir / "tools"
        tools.mkdir(exist_ok=True)
        shutil.copy2(sign_exe, tools / "br-sign.exe")
        shutil.copy2(installer_stub, tools / "br-installer.exe")
        exes = {Path(rel).name: layout_dir / rel for rel in KEYED_LAYOUT_EXES}
        collect_symbols({**exes, SETUP_EXE: installer_stub},
                        [dev_build.cargo_target_dir(env) / "release", static_release], out_dir / "symbols")
        print(f"build_installer: CI layout ready (trust embedded, unsigned): {layout_dir}, tools in {tools}",
              flush=True)
        return

    signed_layout_files: list[Path] = []
    if a.sign and signtool is not None:
        signed_layout_files = sign_layout_binaries(signtool, sign_args, layout_dir, env)
        print(f"build_installer: Authenticode-signed {len(signed_layout_files)} layout file(s):", flush=True)
        for rel in signed_layout_files:
            print(f"  signed: {rel.as_posix()}", flush=True)

    layout_setup = layout_dir / SETUP_EXE
    if signed and trust_dir is not None and key_path is not None:
        # Include BetterRecall-Setup.exe in the layout before signing so integrity.json hashes it;
        # br-sign pack skips it when zipping because br-installer copies it from its own stub bytes.
        shutil.copy2(installer_stub, layout_setup)
        assert_exes_embed_trust([layout_setup], trust_dir)
        run(
            [
                str(sign_exe),
                "manifest",
                str(layout_dir),
                "--key",
                str(key_path),
                "--trust",
                str(trust_dir),
                "--version",
                app_version,
            ],
            env,
        )
        run(
            [str(sign_exe), "verify", str(layout_dir), "--trust", str(trust_dir)],
            env,
        )
    else:
        for stale in (
            layout_dir / "integrity.json",
            layout_dir / "integrity.sig.json",
            layout_dir / "integrity.sig",
            layout_setup,
        ):
            if stale.exists():
                stale.unlink()
        for stale_trust in layout_dir.glob("trust-*.json"):
            stale_trust.unlink()

    suffix = "-dev" if a.dev else "-handcheck" if a.handcheck else ""
    setup_out = out_dir / f"BetterRecall-Setup-{payload_version}{suffix}.exe"
    pack_cmd = [
        str(sign_exe),
        "pack",
        "--stub",
        str(layout_setup if signed else installer_stub),
        "--layout",
        str(layout_dir),
        "--version",
        payload_version,
        "--out",
        str(setup_out),
    ]
    if signed and trust_dir is not None:
        pack_cmd += ["--trust", str(trust_dir)]
    run(pack_cmd, env)

    if a.sign and signtool is not None:
        run([str(signtool), *sign_args, str(setup_out)], _without_passphrase(env))
        print(f"build_installer: Authenticode-signed installer: {setup_out.name}", flush=True)

    notices_out = out_dir / f"BetterRecall-Setup-{payload_version}{suffix}.notices.txt"
    release_layout.write_installer_notices(notices_out)

    if signed and trust_dir is not None and key_path is not None and not a.handcheck:
        run(
            [
                str(sign_exe),
                "update",
                "--installer",
                str(setup_out),
                "--version",
                payload_version,
                "--key",
                str(key_path),
                "--trust",
                str(trust_dir),
                *(["--classic-trust", str(classic_dir)] if classic_dir is not None else []),
                "--out",
                str(out_dir),
            ],
            env,
        )

    size = setup_out.stat().st_size
    digest = sha256_file(setup_out)
    status = "signed" if signed else "UNSIGNED dev build"
    if a.dev:
        status += ", DEV build (not for release)"
    if a.handcheck:
        status = "HAND-CHECK build signed with the evaluation key (not for release)"
    if a.sign:
        status += " + Authenticode"
    print(f"\ninstaller: {setup_out}")
    print(f"size:      {size} bytes")
    print(f"sha256:    {digest}")
    print(f"status:    {status}")
    print(f"notices:   {notices_out}")


if __name__ == "__main__":
    main()
