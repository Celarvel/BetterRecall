# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Helpers shared by the build and release scripts (dev_build.py, build_installer.py, release_layout.py,
virustotal_check.py)."""

import hashlib
import subprocess
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EVAL_ENV = "BR_EVAL_BUILD"  # set by build_installer.py --handcheck


def sha256_file(path: Path) -> str:
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def run(cmd: list[str], env: dict[str, str], cwd: Path = ROOT) -> None:
    print(">", " ".join(cmd), flush=True)
    r = subprocess.run(cmd, cwd=cwd, env=env)
    if r.returncode != 0:
        raise SystemExit(f"command failed ({r.returncode}): {' '.join(cmd)}")


def strip_trust_root_env(env: dict[str, str], *also: str) -> dict[str, str]:
    """A copy of `env` without the trust and release-key variables (any letter case, as on Windows) and without `also`."""
    targets = {"BR_TRUST_ROOT", "BR_RELEASE_PUBKEY", "BETTERRECALLRELEASEPUBKEY", EVAL_ENV, *also}
    return {k: v for k, v in env.items() if k.upper() not in targets}


def crt_static_target_dir(env: dict[str, str]) -> Path:
    """Own target dir for static-CRT builds (RUSTFLAGS differ, so sharing would rebuild everything each time)."""
    base = Path(env["CARGO_TARGET_DIR"]) if env.get("CARGO_TARGET_DIR") else (ROOT / "artifacts" / "cargo")
    return base.resolve() / "crt-static"


def read_cargo_version(cargo_path: Path | None = None) -> str:
    path = cargo_path or (ROOT / "rust" / "Cargo.toml")
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    ver = data.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(ver, str) or not ver.strip():
        raise SystemExit(f"[workspace.package] version not found in {path}")
    return ver.strip()
