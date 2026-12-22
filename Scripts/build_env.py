# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""Shared build folder and speed settings for test and dev builds (used by run_tests.py, dev_build.py,
build_installer.py --dev).

One fixed Cargo folder is reused by every checkout: K:\cache\br-target\dev on the dev PC, artifacts\cargo where
K:\cache does not exist. Release builds stay in artifacts\cargo, so a dev build never replaces the PDBs of a
release. CARGO_TARGET_DIR overrides all of it. The nightly clean-agentic-workspace.ps1 limits the size of the
shared folders and empties them after a Rust update.
"""

import os
import subprocess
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
