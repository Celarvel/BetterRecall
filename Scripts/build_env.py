# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""Shared build folder and speed settings for test and dev builds (used by run_tests.py, dev_build.py,
build_installer.py --dev), and the path rules of release builds.

One fixed Cargo folder is reused by every checkout: K:\cache\br-target\dev on the dev PC, artifacts\cargo where
K:\cache does not exist. Release builds stay in artifacts\cargo, so a dev build never replaces the PDBs of a
release. CARGO_TARGET_DIR overrides all of it. The nightly clean-agentic-workspace.ps1 limits the size of the
shared folders and empties them after a Rust update.

Release builds (shipped_env) replace the build folders in every path the compilers write into a program, so no shipped
file names the Windows account or the folders of the build PC; assert_no_build_paths checks the result. Only the PDB,
which is not shipped, links a crash address to a line, and it is found by its GUID (symbolize_crash.py).

Self-test: python Scripts/build_env.py --self-test
"""

import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SHARED = Path(r"K:\cache\br-target")
SLOTS = ("dev", "agent-1", "agent-2")


def target_dir(slot: str = "dev", env: dict | None = None) -> Path:
    env = os.environ if env is None else env
    if env.get("CARGO_TARGET_DIR"):
        return Path(env["CARGO_TARGET_DIR"])
    if not SHARED.parent.is_dir():
        return ROOT / "artifacts" / "cargo"
    target = SHARED / slot
    target.mkdir(parents=True, exist_ok=True)
    (target / ".last-used").touch()
    return target


def jobs() -> int:
    """BR_BUILD_JOBS, else 60 % of the threads, half of that while another cargo runs."""
    v = os.environ.get("BR_BUILD_JOBS", "").strip()
    if v.isdigit() and int(v) > 0:
        return int(v)
    n = max(4, (os.cpu_count() or 6) * 6 // 10)
    return max(4, n // 2) if _cargo_running() else n


def _cargo_running() -> bool:
    if os.name != "nt":
        return False
    r = subprocess.run(
        ["tasklist", "/FI", "IMAGENAME eq cargo.exe", "/NH"],
        capture_output=True, text=True, errors="replace", creationflags=0x08000000,
    )
    return "cargo.exe" in r.stdout


def dev_env(env: dict, slot: str = "dev", debug_info: bool = False) -> dict:
    """Adds the fast settings to `env`; values already set there win."""
    env["CARGO_TARGET_DIR"] = str(target_dir(slot, env))
    env.setdefault("CARGO_BUILD_JOBS", str(jobs()))
    env.setdefault("CARGO_INCREMENTAL", "1")
    if not debug_info:
        env.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
        env.setdefault("CARGO_PROFILE_TEST_DEBUG", "0")
    return env


def path_maps(target: Path, env: dict | None = None) -> list[tuple[str, str]]:
    """(folder of this PC, name in the program), outer folders first: rustc takes the last match."""
    env = os.environ if env is None else env
    home = Path(env.get("USERPROFILE") or Path.home())
    named = [
        (home, "home"),
        (Path(env.get("CARGO_HOME") or home / ".cargo"), "cargo"),
        (Path(env.get("RUSTUP_HOME") or home / ".rustup"), "rustup"),
        (ROOT, "betterrecall"),
        (target, "target"),
    ]
    maps: dict[str, str] = {}
    for folder, name in named:
        for p in (os.path.abspath(folder), os.path.realpath(folder)):
            maps[p] = name
    return sorted(maps.items(), key=lambda m: len(m[0]))


def shipped_env(env: dict[str, str], target: Path) -> dict[str, str]:
    """Copy of `env` for a release build: rustc (RUSTFLAGS kept) and cl.exe write no folder of this PC."""
    out = dict(env)
    encoded = out.get("CARGO_ENCODED_RUSTFLAGS", "")
    flags = encoded.split("\x1f") if encoded else out.get("RUSTFLAGS", "").split()
    out.pop("RUSTFLAGS", None)
    maps = path_maps(target, env)
    flags += [f"--remap-path-prefix={folder}={name}" for folder, name in maps]
    out["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    trims = [f'/d1trimfile:"{folder}"' for folder, _ in reversed(maps)]
    out["CL"] = " ".join([*([out["CL"]] if out.get("CL") else []), *trims])
    return out


def build_paths_in(data: bytes, target: Path, env: dict | None = None) -> list[str]:
    """The folders of this PC and `Users\\<account>` that `data` names, in ASCII/UTF-8 or UTF-16, any slash and case."""
    env = os.environ if env is None else env
    home = Path(env.get("USERPROFILE") or Path.home())
    names = {folder.rstrip("\\") + "\\" for folder, _ in path_maps(target, env)} | {f"{home.parent.name}\\{home.name}\\"}
    low = data.lower()
    return sorted(
        n for n in names
        if any(n.replace("\\", sep).encode(enc).lower() in low
               for sep in ("\\", "/", "\\\\") for enc in ("utf-8", "utf-16-le"))
    )


def assert_no_build_paths(files: list[Path], target: Path) -> None:
    bad = {f: hits for f in files if (hits := build_paths_in(f.read_bytes(), target))}
    if bad:
        sys.exit("release build: a shipped program names folders of this PC: "
                 + "; ".join(f"{f.name}: {', '.join(hits)}" for f, hits in bad.items()))
    print(f"release build: no folder of this PC in {len(files)} program file(s)", flush=True)


def _self_test() -> None:
    env = {"USERPROFILE": r"C:\Users\Jo Doe", "RUSTFLAGS": "-C target-feature=+crt-static", "CL": "/W3"}
    target = Path(r"C:\Users\Jo Doe\out\cargo")
    got = shipped_env(env, target)
    flags = got["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
    assert flags[:2] == ["-C", "target-feature=+crt-static"] and "RUSTFLAGS" not in got, flags
    home = flags.index(r"--remap-path-prefix=C:\Users\Jo Doe=home")
    for inner in (r"C:\Users\Jo Doe\.cargo=cargo", r"C:\Users\Jo Doe\.rustup=rustup", rf"{target}=target"):
        assert flags.index("--remap-path-prefix=" + inner) > home, "rustc takes the last match: " + inner
    assert f"--remap-path-prefix={ROOT}=betterrecall" in flags, flags
    assert got["CL"].startswith("/W3 ") and r'/d1trimfile:"C:\Users\Jo Doe\.cargo"' in got["CL"], got["CL"]
    assert env["CL"] == "/W3" and "CARGO_ENCODED_RUSTFLAGS" not in env
    again = shipped_env({**env, "CARGO_ENCODED_RUSTFLAGS": "-C\x1fopt-level=3"}, target)
    assert again["CARGO_ENCODED_RUSTFLAGS"].startswith("-C\x1fopt-level=3\x1f--remap"), again

    # D-4: 0.7.0 programs named C:\Users\<account>\.cargo\registry (ASCII; UTF-16 in the asserts of C code).
    leak = r"C:\Users\Jo Doe\.cargo\registry\src\x.rs"
    for text in (leak, leak.upper(), leak.replace("\\", "/"), leak.replace("\\", "\\\\"), str(target / "a.rs"),
                 str(ROOT / "rust" / "x"), r"D:\users\jo doe\x"):
        for enc in ("utf-8", "utf-16-le"):
            assert build_paths_in(b"MZ\0" + text.encode(enc) + b"\0", target, env), (text, enc)
    clean = r"cargo\registry\src\x.rs crates\br-agent\src\main.rs owner (@Jo Doe) C:\Users\Jo Doe2\x"
    assert build_paths_in(clean.encode() + clean.encode("utf-16-le"), target, env) == []
    print("build_env self-test ok")


if __name__ == "__main__":
    if "--self-test" in sys.argv:
        _self_test()
    else:
        sys.exit(__doc__)
