# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
r"""Build every BetterRecall process into the install layout (docs/v1-design.md section 2).

Usage: python Scripts/dev_build.py [--out DIR] [--config Release|Debug] [--test] [--only Agent,UI,...] [--run] [--release] [--trust-root DIR [--handcheck]]
Default output: artifacts/dev. Run from anywhere; paths resolve from the repo root.
Needs only Rust (rustup, rust/rust-toolchain.toml) and Python: since 0.4.3 there is no .NET build. One cargo run
builds br-agent, br-cli, br-mcp and br-worker; the native DLLs they load come from pinned NuGet packages and the
repo's native/ folder (Scripts/native_deps.py).
--run starts the built agent afterwards with its own data folder (BETTERRECALL_DEV_HOME, default
K:\scratch\betterrecall-dev-home) and --no-autostart; --run-only starts it without building.
Dev builds compile into the shared folder of Scripts/build_env.py, release builds into artifacts/cargo;
CARGO_TARGET_DIR overrides both.
The output folder gets a .devbuild marker: an agent started from it refuses the real data folder
(%LOCALAPPDATA%\BetterRecall) unless given --allow-default-home.
--release (implied for an output folder under artifacts/release): no marker, third-party
licence notices in LICENSES/third-party, no .pdb, .lib or createdump.exe (Scripts/release_layout.py), and no folder or
account name of the build PC in any program (build_env.shipped_env, checked after the build).
--trust-root DIR embeds trust-1.json and trust-1.sig.json (sets BR_TRUST_ROOT for Rust builds).
--handcheck: DIR is the evaluation chain (sets BR_EVAL_BUILD, see build_installer.py --handcheck).
"""
import argparse
import concurrent.futures
import os
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_env  # noqa: E402
import native_deps  # noqa: E402
import release_layout  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
VSWHERE_DIR = r"C:\Program Files (x86)\Microsoft Visual Studio\Installer"

# project -> subfolder of the install dir. UI is the Rust crate br-ui (GPUI) with a static CRT, built by build_ui();
# the others come from one cargo run (build_rust) plus their native DLLs (native_deps).
LAYOUT = {
    "Agent": "",
    "Cli": "",
    "Mcp": "",
    "Worker": "worker",
    "UI": "ui",
}
# project -> (cargo package, exe cargo builds, exe name in the layout: InstallLayout in br-contracts)
RUST_EXES = {
    "Agent": ("br-agent", "br-agent.exe", "BetterRecall.Agent.exe"),
    "Cli": ("br-cli", "betterrecall.exe", "betterrecall.exe"),
    "Mcp": ("br-mcp", "betterrecall-mcp.exe", "betterrecall-mcp.exe"),
    "Worker": ("br-worker", "br-worker.exe", "BetterRecall.Worker.exe"),
}
TRAY_ICONS = ("tray-dark.ico", "tray-light.ico")
UI_EXE = "BetterRecall.UI.exe"  # InstallLayout.UiExe; the agent trusts and starts ui\BetterRecall.UI.exe
DEV_MARKER = release_layout.DEV_MARKER  # InstallLayout.DevBuildMarker
DEV_ENV = "BR_DEV_BUILD"  # set by build_installer.py --dev
EVAL_ENV = "BR_EVAL_BUILD"


def dev_home() -> Path:
    return Path(os.environ.get("BETTERRECALL_DEV_HOME", r"K:\scratch\betterrecall-dev-home"))


def start_agent(out: Path) -> None:
    """Starts the dev agent detached with BETTERRECALL_HOME in its environment (works from any shell)."""
    home = dev_home()
    home.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["BETTERRECALL_HOME"] = str(home)
    exe = out / "BetterRecall.Agent.exe"
    flags = getattr(subprocess, "DETACHED_PROCESS", 0) | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
    subprocess.Popen([str(exe), "--no-autostart"], cwd=out, env=env, creationflags=flags, close_fds=True)
    print(f"started {exe} with BETTERRECALL_HOME={home}")


def strip_trust_root_env(env: dict[str, str]) -> dict[str, str]:
    """Return a copy of `env` with ambient trust/release-key vars removed (case-insensitive for Windows)."""
    targets = {"BR_TRUST_ROOT", "BR_RELEASE_PUBKEY", "BETTERRECALLRELEASEPUBKEY", EVAL_ENV}
    return {k: v for k, v in env.items() if k.upper() not in targets}


def clean_layout_dir(out: Path, has_only_filter: bool) -> None:
    """Remove stale root files before a full build (partial `--only` builds keep existing files)."""
    if not has_only_filter and out.exists():
        shutil.rmtree(out)


def _self_test() -> None:
    import tempfile

    # S7-12: ambient trust/pubkey vars stripped regardless of Windows upper-casing.
    cleaned = strip_trust_root_env({
        "PATH": "C:\\Windows",
        "BR_TRUST_ROOT": "trust-dir",
        "BR_RELEASE_PUBKEY": "k.pem",
        "BETTERRECALLRELEASEPUBKEY": "k.pem",
        "BetterRecallReleasePubKey": "k.pem",
        "br_eval_build": "1",
    })
    assert list(cleaned.keys()) == ["PATH"], f"unexpected keys: {cleaned}"

    # 0.4.3: every non-UI project has a cargo exe, and the layout names match br-contracts InstallLayout.
    assert set(RUST_EXES) == set(LAYOUT) - {"UI"}, sorted(RUST_EXES)
    layout_rs = (ROOT / "rust" / "crates" / "br-contracts" / "src" / "layout.rs").read_text(encoding="utf-8")
    for _, _, name in RUST_EXES.values():
        assert f'"{name}"' in layout_rs or f'\\{name}"' in layout_rs, f"{name} not in br-contracts layout.rs"

    # Sweep 9 F1: the UI build gets the trust root when one is given, and never an ambient one.
    ambient = {"PATH": "x", "BR_TRUST_ROOT": "ambient-dir", "BR_RELEASE_PUBKEY": "ambient.pem"}
    assert "BR_TRUST_ROOT" not in ui_build_env(ambient, None)
    assert "BR_RELEASE_PUBKEY" not in ui_build_env(ambient, None)
    assert ui_build_env(ambient, Path("trust-dir"))["BR_TRUST_ROOT"] == str(Path("trust-dir"))
    assert EVAL_ENV not in ui_build_env({**ambient, EVAL_ENV: "1"}, Path("trust-dir"))
    assert ui_build_env(ambient, Path("trust-dir"), True)[EVAL_ENV] == "1"

    # S7-17: full build cleans root, `--only` build preserves existing files.
    scratch = Path(r"K:\scratch")
    tmp_parent = scratch if scratch.is_dir() else None
    with tempfile.TemporaryDirectory(dir=tmp_parent) as td:
        layout = Path(td) / "layout"
        layout.mkdir()
        stale = layout / "stale.dll"
        stale.write_bytes(b"old")
        clean_layout_dir(layout, has_only_filter=True)
        assert stale.exists()
        clean_layout_dir(layout, has_only_filter=False)
        assert not layout.exists()
    print("dev_build self-test ok")


def program_files(layout: Path) -> list[Path]:
    return sorted(p for p in layout.rglob("*") if p.suffix.lower() in (".exe", ".dll"))


def crt_static_target_dir(env: dict[str, str]) -> Path:
    """Own target dir for static-CRT builds (RUSTFLAGS differ, so sharing would rebuild everything each time)."""
    base = Path(env["CARGO_TARGET_DIR"]) if env.get("CARGO_TARGET_DIR") else (ROOT / "artifacts" / "cargo")
    return base.resolve() / "crt-static"


def ui_build_env(env: dict[str, str], trust_root: Path | None, handcheck: bool = False) -> dict[str, str]:
    """Env for the br-ui build: the trust root when given (sweep 9 F1: the UI runs the same start check as
    every other exe, R9/R10), never an ambient one."""
    ui_env = strip_trust_root_env(env)
    if trust_root is not None:
        ui_env["BR_TRUST_ROOT"] = str(trust_root)
    if handcheck:
        ui_env[EVAL_ENV] = "1"
    return ui_env


def build_ui(dest: Path, config: str, env: dict[str, str], trust_root: Path | None = None, shipped: bool = False,
             handcheck: bool = False) -> None:
    """br-ui with a static CRT: the UI then starts on a PC without the VC++ runtime (docs/gpui-spike-report.md)."""
    if not shutil.which("cargo"):
        sys.exit("cargo not found on PATH; install Rust via rustup (https://rustup.rs)")
    ui_env = ui_build_env(env, trust_root, handcheck)
    ui_env["RUSTFLAGS"] = (ui_env.get("RUSTFLAGS", "").strip() + " -C target-feature=+crt-static").strip()
    target = crt_static_target_dir(env)
    if shipped:
        ui_env = build_env.shipped_env(ui_env, cargo_target_dir(env))
    release = config.lower() == "release"
    run(["cargo", "build", "-p", "br-ui", "-j", build_jobs(), "--target-dir", str(target), *(["--release"] if release else [])],
        ui_env, cwd=ROOT / "rust")
    shutil.copy2(target / ("release" if release else "debug") / "br-ui.exe", dest / UI_EXE)


def build_jobs() -> str:
    """Cargo jobs per build: BR_BUILD_JOBS, else every core but two (the PC stays usable)."""
    v = os.environ.get("BR_BUILD_JOBS", "").strip()
    if v.isdigit() and int(v) > 0:
        return v
    return str(max(4, (os.cpu_count() or 6) - 2))


def cargo_target_dir(env: dict[str, str]) -> Path:
    return (Path(env["CARGO_TARGET_DIR"]) if env.get("CARGO_TARGET_DIR") else (ROOT / "artifacts" / "cargo")).resolve()


def build_rust(projects: list[str], dest_root: Path, config: str, env: dict[str, str], shipped: bool = False) -> None:
    """One cargo run for every selected non-UI exe, then each exe, its native DLLs and the tray icons into the layout."""
    selected = [p for p in projects if p in RUST_EXES]
    if not selected:
        return
    if not shutil.which("cargo"):
        sys.exit("cargo not found on PATH; install Rust via rustup (https://rustup.rs)")
    release = config.lower() == "release"
    target = cargo_target_dir(env)
    if shipped:
        env = build_env.shipped_env(env, target)
    pkgs = [arg for p in selected for arg in ("-p", RUST_EXES[p][0])]
    run(["cargo", "build", *pkgs, "-j", build_jobs(), "--target-dir", str(target), *(["--release"] if release else [])],
        env, cwd=ROOT / "rust")
    built = target / ("release" if release else "debug")
    for p in selected:
        _, exe, name = RUST_EXES[p]
        dest = dest_root / LAYOUT[p] if LAYOUT[p] else dest_root
        dest.mkdir(parents=True, exist_ok=True)
        shutil.copy2(built / exe, dest / name)
    subdirs = {LAYOUT[p] for p in selected if p in ("Agent", "Worker")}
    if subdirs:
        native_deps.stage(dest_root, subdirs)
    if "Agent" in selected:
        (dest_root / "icons").mkdir(exist_ok=True)
        for ico in TRAY_ICONS:
            shutil.copy2(ROOT / "assets" / "icons" / ico, dest_root / "icons" / ico)


def run(cmd: list[str], env: dict, cwd: Path = ROOT) -> None:
    print(">", " ".join(cmd), flush=True)
    r = subprocess.run(cmd, cwd=cwd, env=env)
    if r.returncode != 0:
        sys.exit(f"failed ({r.returncode}): {' '.join(cmd)}")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(ROOT / "artifacts" / "dev"))
    ap.add_argument("--config", default="Release")
    ap.add_argument("--test", action="store_true", help="run every test project first")
    ap.add_argument("--only", default="", help="comma list of projects from: " + ",".join(LAYOUT))
    ap.add_argument("--run", action="store_true", help="start the dev agent on its own data folder after the build")
    ap.add_argument("--run-only", action="store_true", help="start the dev agent without building")
    ap.add_argument("--release", action="store_true", help="release layout: no dev marker, licence notices, no pdb/lib/createdump")
    ap.add_argument("--trust-root", default="", help="folder holding trust-1.json and trust-1.sig.json (sets BR_TRUST_ROOT)")
    ap.add_argument("--handcheck", action="store_true", help="--trust-root is the evaluation chain (sets BR_EVAL_BUILD)")
    ap.add_argument("--self-test", action="store_true", help="run build script self-tests")
    a = ap.parse_args()

    if a.self_test:
        _self_test()
        return

    env = os.environ.copy()
    if VSWHERE_DIR not in env.get("PATH", ""):
        env["PATH"] = env.get("PATH", "") + os.pathsep + VSWHERE_DIR

    out = Path(a.out).resolve()
    if a.run_only:
        start_agent(out)
        return
    only = [p.strip() for p in a.only.split(",") if p.strip()] or list(LAYOUT)
    for p in only:
        if p not in LAYOUT:
            sys.exit(f"unknown project {p}")

    if a.test:
        if not shutil.which("cargo"):
            sys.exit("cargo not found on PATH; install Rust via rustup (https://rustup.rs)")
        rust_env = strip_trust_root_env(env)
        build_env.dev_env(rust_env)
        run(["cargo", "test", "--workspace"], rust_env, cwd=ROOT / "rust")

    release_out = a.release or (ROOT / "artifacts" / "release") in out.parents
    shipped = release_out and not env.get(DEV_ENV)
    if not release_out:
        env["CARGO_TARGET_DIR"] = str(build_env.target_dir(env=env))
    publish_env = strip_trust_root_env(env)
    trust_root: Path | None = None
    if a.trust_root:
        trust_root = Path(a.trust_root).resolve()
        if not (trust_root / "trust-1.json").is_file() or not (trust_root / "trust-1.sig.json").is_file():
            sys.exit(f"--trust-root must contain trust-1.json and trust-1.sig.json: {trust_root}")
        publish_env["BR_TRUST_ROOT"] = str(trust_root)
    if a.handcheck:
        publish_env[EVAL_ENV] = "1"

    clean_layout_dir(out, bool(a.only))

    for p in only:
        dest = out / LAYOUT[p] if LAYOUT[p] else out
        if LAYOUT[p] and dest.exists():
            shutil.rmtree(dest)  # subfolder belongs to one project only
        dest.mkdir(parents=True, exist_ok=True)
    # The UI builds into its own static-CRT target folder, so both cargo runs can go at once.
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        jobs = [pool.submit(build_rust, only, out, a.config, publish_env, shipped)]
        if "UI" in only:
            jobs.append(pool.submit(build_ui, out / LAYOUT["UI"], a.config, env, trust_root, shipped, a.handcheck))
        for job in jobs:
            job.result()

    if release_out:
        if a.run:
            sys.exit("--run needs a dev build (a release layout has no .devbuild marker)")
        release_layout.finish(out)
        if shipped:
            build_env.assert_no_build_paths(program_files(out), cargo_target_dir(env))
        print(f"\nrelease layout: {out}")
        return

    release_layout.copy_vc_runtime(out, release_layout.vc_runtime_dir())

    # The agent refuses the default data folder when it finds this marker next to it (InstallLayout.RefusesHome).
    (out / DEV_MARKER).write_text("dev build: needs its own BETTERRECALL_HOME\n", encoding="utf-8")

    print(f"\ninstall dir: {out}")
    # A dev agent gets its own data folder and never registers autostart: on the real folder it would open the user's
    # store with dev code and repoint their startup entry at artifacts\dev. `set X=Y && ...` only works in cmd.exe.
    home = dev_home()
    exe = out / "BetterRecall.Agent.exe"
    print("start (any shell):  python Scripts/dev_build.py --run-only" + (f' --out "{out}"' if a.out != str(ROOT / "artifacts" / "dev") else ""))
    print(f'  cmd:        set "BETTERRECALL_HOME={home}" && "{exe}" --no-autostart')
    print(f"  PowerShell: $env:BETTERRECALL_HOME='{home}'; & '{exe}' --no-autostart")
    print(f"  bash:       BETTERRECALL_HOME='{home}' '{exe.as_posix()}' --no-autostart &")
    if a.run:
        start_agent(out)


if __name__ == "__main__":
    main()
