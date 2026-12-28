# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Release-layout rules shared by dev_build.py (--release) and package_single.py.

- Never shipped: .pdb, .lib (import libraries such as worker/onnxruntime.lib), createdump.exe (can write full memory
  dumps of processes holding decrypted data) and the .devbuild marker (the agent would refuse the real data folder).
- Third-party notices: every pinned NuGet package whose native DLLs ship (Scripts/native_deps.py) and every Rust
  crate the shipped exes link (normal dependencies from cargo metadata) contributes its licence and notice files to
  LICENSES/third-party/NOTICES.txt (each different text once), and LICENSES/third-party/README.txt lists each package
  and crate with the licence its metadata declares and the numbers of its texts. Native pieces in the repo
  (native/*LICENSE*) are included too.
- Visual C++ runtime, app-local: the worker (OpenVINO, ONNX Runtime), the agent and its libvpl.dll import the VC++ 2015-2022
  runtime, which a clean Windows lacks (the worker then cannot start). The DLLs they import are copied from the Visual
  Studio redist folder (VCToolsRedistDir, else the newest Microsoft.VC14*.CRT under Program Files) next to them, in the
  layout root and worker/. Visual Studio's licence terms allow that as distributable code; README.txt lists it.

Self-test: python Scripts/release_layout.py --self-test
"""
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))  # native_deps, dev_build (also under python -I)
from common import read_cargo_version  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
DEV_MARKER = ".devbuild"  # InstallLayout.DevBuildMarker
JUNK_NAMES = {"createdump.exe", DEV_MARKER}
JUNK_SUFFIXES = {".pdb", ".lib"}
NOTICE_WORDS = ("license", "licence", "notice", "copying", "copyright")
THIRD_PARTY = Path("LICENSES") / "third-party"
# Imported by worker/*.dll (msvcp140_1 and _codecvt_ids by OpenVINO GenAI), the Rust exes and the agent's libvpl.dll (dumpbin /dependents).
VC_RUNTIME_DLLS = ("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "msvcp140_1.dll", "msvcp140_codecvt_ids.dll")
VC_RUNTIME_DIRS = (".", "worker")
# Projects built into a release layout (dev_build.py LAYOUT).
SHIPPED_PROJECTS = ("Agent", "Cli", "Mcp", "Worker", "UI")


def is_shipped(rel: Path) -> bool:
    """False for files the release must not contain (rel: path inside the layout)."""
    name = rel.name.lower()
    return name not in JUNK_NAMES and rel.suffix.lower() not in JUNK_SUFFIXES


def prune(layout: Path) -> list[Path]:
    """Deletes every file is_shipped refuses. Returns the paths removed (relative)."""
    removed = []
    for p in sorted(layout.rglob("*")):
        if p.is_file() and not is_shipped(p.relative_to(layout)):
            p.unlink()
            removed.append(p.relative_to(layout))
    return removed


def _is_crate_notice(name: str) -> bool:
    """Top-level LICENSE, COPYING or NOTICE file of a crate."""
    p = Path(name)
    if p.suffix.lower() in {".rs", ".toml", ".lock", ".json", ".xml", ".dll", ".exe", ".lib"}:
        return False
    return any(w in p.name.lower() for w in NOTICE_WORDS)


def parse_cargo_metadata(data: dict, root_name: str = "br-worker") -> dict[tuple[str, str], tuple[str, Path, list[str], str]]:
    """(name, version) -> (licence, crate_dir, notice_files, url) for root_name's normal (non-dev, non-build) graph; our own crates
    are left out, patched ones in rust/vendor are listed."""
    by_id = {p["id"]: p for p in data.get("packages", [])}
    nodes = {n["id"]: n for n in data.get("resolve", {}).get("nodes", [])}
    root_id = next((p["id"] for p in data.get("packages", []) if p.get("name") == root_name and p.get("source") is None), None)
    if root_id is None:
        raise SystemExit(f"release layout: crate {root_name} not found in cargo metadata")

    seen: set[str] = set()
    stack = [root_id]
    while stack:
        cur = stack.pop()
        if cur in seen:
            continue
        seen.add(cur)
        node = nodes.get(cur)
        if not node:
            continue
        for dep in node.get("deps", []):
            kinds = dep.get("dep_kinds", [])
            if not kinds or any(k.get("kind") is None for k in kinds):
                stack.append(dep["pkg"])

    found: dict[tuple[str, str], tuple[str, Path, list[str], str]] = {}
    for pid in seen:
        pkg = by_id.get(pid)
        if not pkg or (pkg.get("source") is None and "vendor" not in Path(pkg["manifest_path"]).parts):
            continue
        key = (pkg["name"], pkg["version"])
        if key in found:
            continue
        crate_dir = Path(pkg["manifest_path"]).parent
        files: list[str] = []
        if crate_dir.is_dir():
            files = sorted(p.name for p in crate_dir.iterdir() if p.is_file() and _is_crate_notice(p.name))
            lic_file = pkg.get("license_file")
            if lic_file and (crate_dir / lic_file).is_file() and lic_file not in files:
                files.append(lic_file)
        licence = pkg.get("license") or pkg.get("license_file") or "see crate"
        url = pkg.get("repository") or pkg.get("homepage") or ""
        found[key] = (licence, crate_dir, files, url)
    return found


RUST_BINARIES = ("br-agent", "br-worker", "br-cli", "br-mcp", "br-ui")  # shipped in the install layout


def rust_crates(roots: tuple[str, ...] = RUST_BINARIES) -> dict[tuple[str, str], tuple[str, Path, list[str], str]]:
    """Collects normal dependencies of the shipped Rust binaries from cargo metadata for x86_64-pc-windows-msvc."""
    if not shutil.which("cargo"):
        raise SystemExit("release layout: cargo not found on PATH (install Rust via rustup)")
    r = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--filter-platform", "x86_64-pc-windows-msvc"],
        cwd=ROOT / "rust",
        capture_output=True,
        text=True,
        encoding="utf-8",
    )
    if r.returncode != 0:
        raise SystemExit(f"release layout: cargo metadata failed ({r.returncode}): {r.stderr.strip()}")
    meta = json.loads(r.stdout)
    found: dict[tuple[str, str], tuple[str, Path, list[str], str]] = {}
    for root in roots:
        found.update(parse_cargo_metadata(meta, root))
    return found


NOTICES_FILE = "NOTICES.txt"


def merge_notices(staged: Path, lines: list[str]) -> tuple[list[str], str]:
    """Merges the staged notice files into one text that holds each different file text once. Returns the README lines
    with the number of its text added to each file line, and the merged text."""
    texts: dict[str, list[str]] = {}
    for p in sorted(q for q in staged.rglob("*") if q.is_file()):
        text = p.read_bytes().decode("utf-8-sig").replace("\r\n", "\n").strip("\n")
        texts.setdefault(text, []).append(p.relative_to(staged).as_posix())
    number = {rel: i for i, rels in enumerate(texts.values(), 1) for rel in rels}
    out = [f"{line}: text {number[line.strip()]}" if line.startswith("    ") else line for line in lines]
    left = set(number) - {line.strip() for line in lines if line.startswith("    ")}
    if left:
        raise SystemExit(f"release layout: notice files missing from the README list: {', '.join(sorted(left))}")
    bar = "=" * 100
    parts = ["Licence and notice texts of the third-party components listed in README.txt\n"]
    for i, (text, rels) in enumerate(texts.items(), 1):
        used = "\n".join(f"    {rel}" for rel in rels)
        parts.append(f"{bar}\nText {i}, from:\n{used}\n{bar}\n\n{text}\n")
    return out, "\n".join(parts)


def write_notices(
    layout: Path,
    package_notices,
    native_notices: list[Path],
    crates: dict[tuple[str, str], tuple[str, Path, list[str], str]] | None = None,
) -> int:
    """Fills LICENSES/third-party in the layout. Returns the number of packages and crates listed."""
    dest = layout / THIRD_PARTY
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)
    head = [
        "Third-party components in this build",
        "",
        "Each NuGet package and Rust crate below is listed with the licence its package metadata declares, followed by the",
        f"licence and notice files shipped inside it. The number after a file name is its text in {NOTICES_FILE}; equal texts",
        "are stored once. Native components built from source are listed at the end.",
        "",
    ]
    with tempfile.TemporaryDirectory() as tmp:
        staged = Path(tmp)
        # package_notices(folder) copies each NuGet package's notices and returns its README lines
        # (native_deps.write_package_notices in a real build).
        lines = package_notices(staged)
        n_pkgs = sum(1 for line in lines if not line.startswith(" "))
        if crates:
            lines += ["", "Rust crates:"]
            for (cname, ver), (licence, crate_dir, files, url) in sorted(crates.items(), key=lambda kv: (kv[0][0].lower(), kv[0][1])):
                lines.append(f"{cname} {ver}: {licence}" + (f"; {url}" if url else ""))
                for f in files:
                    src = crate_dir / f
                    if src.is_file():
                        target = staged / f"{cname}-{ver}" / Path(f).name
                        target.parent.mkdir(parents=True, exist_ok=True)
                        shutil.copy2(src, target)
                        lines.append(f"    {target.relative_to(staged).as_posix()}")
        if native_notices:
            lines += ["", "Native components:"]
            (staged / "native").mkdir(exist_ok=True)
            for src in native_notices:
                shutil.copy2(src, staged / "native" / src.name)
                lines.append(f"    native/{src.name}")
        lines, notices = merge_notices(staged, lines)
    (dest / NOTICES_FILE).write_text(notices, encoding="utf-8")
    (dest / "README.txt").write_text("\n".join(head + lines) + "\n", encoding="utf-8")
    return n_pkgs + len(crates or {})


def write_installer_notices(
    out_file: Path,
    crates: dict[tuple[str, str], tuple[str, Path, list[str], str]] | None = None,
) -> int:
    """Writes a third-party Rust crate notice index for the installer stub (br-installer)."""
    resolved = rust_crates(("br-installer",)) if crates is None else crates
    lines = [
        "Third-party Rust crates linked into BetterRecall-Setup (br-installer)",
        "",
    ]
    for (cname, ver), (licence, _crate_dir, _files, url) in sorted(
        resolved.items(), key=lambda kv: (kv[0][0].lower(), kv[0][1])
    ):
        lines.append(f"{cname} {ver}: {licence}" + (f"; {url}" if url else ""))
    out_file.parent.mkdir(parents=True, exist_ok=True)
    out_file.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return len(resolved)


def vc_runtime_dir() -> Path:
    """Folder holding the x64 VC++ runtime DLLs to ship: VCToolsRedistDir from a VS developer shell, else the newest
    Visual Studio install's Microsoft.VC14*.CRT folder."""
    import os
    env = os.environ.get("VCToolsRedistDir")
    cands = sorted(Path(env).glob("x64/Microsoft.VC14*.CRT")) if env else []
    if not cands:
        pf = Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "Microsoft Visual Studio"
        cands = sorted(pf.glob("*/*/VC/Redist/MSVC/*/x64/Microsoft.VC14*.CRT"),
                       key=lambda p: [int(x) if x.isdigit() else 0 for x in p.parent.parent.name.split(".")])
    for c in reversed(cands):
        if all((c / d).is_file() for d in VC_RUNTIME_DLLS):
            return c
    raise SystemExit("release layout: Visual C++ runtime redist folder not found (install the VS C++ workload)")


def copy_vc_runtime(layout: Path, src: Path) -> list[Path]:
    """Copies VC_RUNTIME_DLLS from src into each VC_RUNTIME_DIRS folder present in the layout."""
    out = []
    for d in VC_RUNTIME_DIRS:
        target = layout / d
        if not target.is_dir():
            continue
        for dll in VC_RUNTIME_DLLS:
            shutil.copy2(src / dll, target / dll)
            out.append(target / dll)
    return out


RELEASE_NOTES = "RELEASE-NOTES.md"  # br-ui release_notes.rs reads it next to BetterRecall.UI.exe (0.4.6 S9)


def copy_release_notes(layout: Path, version: str, root: Path = ROOT) -> Path:
    """docs/releases/v{version}-release-notes.md -> <layout>/RELEASE-NOTES.md; a release build without notes fails."""
    src = root / "docs" / "releases" / f"v{version}-release-notes.md"
    if not src.is_file():
        sys.exit(f"release notes missing: {src} (write them before a release build)")
    dest = layout / RELEASE_NOTES
    shutil.copy2(src, dest)
    return dest


BANNER = "WHATS-NEW.png"  # br-agent update_news.rs sends it with the `update` trigger of Recall Gate (0.8.0)


def copy_banner(layout: Path, version: str, root: Path = ROOT) -> Path | None:
    """docs/images/releases/{number}-dark.png -> <layout>/WHATS-NEW.png; without a banner the trigger has no picture."""
    src = root / "docs" / "images" / "releases" / f"{version.split('-')[0]}-dark.png"
    if not src.is_file():
        print(f"release layout: no banner {src.name}, the update trigger sends no picture")
        return None
    dest = layout / BANNER
    shutil.copy2(src, dest)
    return dest


def finish(layout: Path, version: str | None = None) -> None:
    """Release layout: own licences, release notes, third-party notices, junk removed."""
    for f in ("LICENSE", "LICENSING.md"):
        shutil.copy2(ROOT / f, layout / f)
    copy_release_notes(layout, version or read_cargo_version())
    copy_banner(layout, version or read_cargo_version())
    lic = layout / "LICENSES"
    if lic.exists():
        shutil.rmtree(lic)
    shutil.copytree(ROOT / "LICENSES", lic)
    import native_deps
    n = write_notices(layout, native_deps.write_package_notices, native_deps.repo_notice_files(), rust_crates())
    vc = vc_runtime_dir()
    copied = copy_vc_runtime(layout, vc)
    with open(layout / THIRD_PARTY / "README.txt", "a", encoding="utf-8") as f:
        f.write(f"\nMicrosoft Visual C++ 2015-2022 runtime ({vc.parent.parent.name}, x64), app-local: "
                + ", ".join(VC_RUNTIME_DLLS) + "; Microsoft Visual Studio licence terms, distributable code\n")
    removed = prune(layout)
    print(f"release layout: {n} third-party packages listed, {len(copied)} VC++ runtime files, {len(removed)} files removed"
          + (f" ({', '.join(sorted({r.name for r in removed})[:6])}...)" if removed else ""))


def _self_test() -> None:
    import dev_build  # every published project ships, and nothing else does
    assert set(dev_build.LAYOUT) == set(SHIPPED_PROJECTS), (sorted(dev_build.LAYOUT), SHIPPED_PROJECTS)
    assert not is_shipped(Path("worker/createdump.exe")) and not is_shipped(Path("ui/CreateDump.exe"))
    assert not is_shipped(Path("worker/onnxruntime.lib")) and not is_shipped(Path("BetterRecall.Agent.pdb"))
    assert not is_shipped(Path(DEV_MARKER))
    assert is_shipped(Path("worker/onnxruntime.dll")) and is_shipped(Path("LICENSES/third-party/README.txt"))
    with tempfile.TemporaryDirectory() as tmp:
        t = Path(tmp)
        def demo_notices(dest: Path) -> list[str]:
            (dest / "Demo.Pkg-1.0.0").mkdir(parents=True, exist_ok=True)
            (dest / "Demo.Pkg-1.0.0" / "LICENSE.txt").write_text("MIT demo", encoding="utf-8")
            return ["Demo.Pkg 1.0.0: MIT; (c) Demo", "    Demo.Pkg-1.0.0/LICENSE.txt"]

        layout = t / "layout"
        (layout / "worker").mkdir(parents=True)
        for f in ("worker/createdump.exe", "worker/onnxruntime.lib", "worker/a.dll", DEV_MARKER, "x.pdb"):
            (layout / f).write_bytes(b"x")
        assert write_notices(layout, demo_notices, []) == 1
        readme = (layout / THIRD_PARTY / "README.txt").read_text(encoding="utf-8")
        assert "Demo.Pkg 1.0.0: MIT; (c) Demo" in readme, readme
        assert "    Demo.Pkg-1.0.0/LICENSE.txt: text 1" in readme.splitlines(), readme
        assert "MIT demo" in (layout / THIRD_PARTY / NOTICES_FILE).read_text(encoding="utf-8")
        removed = {r.as_posix() for r in prune(layout)}
        assert removed == {"worker/createdump.exe", "worker/onnxruntime.lib", DEV_MARKER, "x.pdb"}, removed
        assert (layout / "worker" / "a.dll").exists()
        # Release notes bundled under the fixed name (0.4.6 S9); missing notes fail the build
        (t / "docs" / "releases").mkdir(parents=True)
        (t / "docs" / "releases" / "v9.9.9-test-release-notes.md").write_text("# Notes", encoding="utf-8")
        assert copy_release_notes(layout, "9.9.9-test", t) == layout / RELEASE_NOTES
        assert (layout / RELEASE_NOTES).read_text(encoding="utf-8") == "# Notes"
        assert is_shipped(Path(RELEASE_NOTES))
        try:
            copy_release_notes(layout, "9.9.8", t)
            raise AssertionError("missing release notes must fail")
        except SystemExit:
            pass
        assert read_cargo_version()
        # VC++ runtime copied next to the root and worker binaries (T2)
        crt = t / "crt"
        crt.mkdir()
        for dll in VC_RUNTIME_DLLS:
            (crt / dll).write_bytes(b"MZ")
        copied = copy_vc_runtime(layout, crt)
        assert len(copied) == 2 * len(VC_RUNTIME_DLLS), copied
        assert (layout / "worker" / "vcruntime140.dll").is_file() and (layout / "msvcp140.dll").is_file()
        assert is_shipped(Path("worker/msvcp140.dll"))
        # Rust crate notices: normal deps via workspace crates included, dev/build deps excluded
        crate_dir = t / "crates" / "demo-crate-1.2.3"
        crate_dir.mkdir(parents=True)
        (crate_dir / "LICENSE-MIT").write_text("MIT crate", encoding="utf-8")
        (crate_dir / "NOTICE").write_text("Notice text", encoding="utf-8")
        (crate_dir / "lib.rs").write_text("// license", encoding="utf-8")
        meta = {
            "packages": [
                {"id": "br-worker", "name": "br-worker", "version": "0.3.0", "source": None, "manifest_path": str(t / "w" / "Cargo.toml")},
                {"id": "br-contracts", "name": "br-contracts", "version": "0.3.0", "source": None, "manifest_path": str(t / "c" / "Cargo.toml")},
                {"id": "demo-crate", "name": "demo-crate", "version": "1.2.3", "source": "registry+crates", "license": "MIT",
                 "repository": "https://example.test/demo", "manifest_path": str(crate_dir / "Cargo.toml")},
                {"id": "patched", "name": "patched", "version": "2.0.0", "source": None, "license": "Apache-2.0",
                 "manifest_path": str(t / "vendor" / "patched" / "Cargo.toml")},
                {"id": "dev-only", "name": "dev-only", "version": "0.1.0", "source": "registry+crates", "license": "MIT", "manifest_path": str(crate_dir / "Cargo.toml")},
                {"id": "build-only", "name": "build-only", "version": "0.1.0", "source": "registry+crates", "license": "MIT", "manifest_path": str(crate_dir / "Cargo.toml")},
            ],
            "resolve": {"nodes": [
                {"id": "br-worker", "deps": [
                    {"pkg": "br-contracts", "dep_kinds": [{"kind": None}]},
                    {"pkg": "dev-only", "dep_kinds": [{"kind": "dev"}]},
                ]},
                {"id": "br-contracts", "deps": [
                    {"pkg": "demo-crate", "dep_kinds": [{"kind": None}]},
                    {"pkg": "patched", "dep_kinds": [{"kind": None}]},
                    {"pkg": "build-only", "dep_kinds": [{"kind": "build"}]},
                ]},
                {"id": "demo-crate", "deps": []},
                {"id": "patched", "deps": []},
            ]},
        }
        crates = parse_cargo_metadata(meta)
        assert set(crates) == {("demo-crate", "1.2.3"), ("patched", "2.0.0")}, \
            f"a patched third-party crate in rust/vendor lost its licence notice: {crates}"
        assert set(RUST_BINARIES) == {"br-agent", "br-worker", "br-cli", "br-mcp", "br-ui"}
        assert all(r in [p["name"] for p in json.loads(subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT / "rust", capture_output=True,
            text=True, encoding="utf-8", check=True).stdout)["packages"]] for r in RUST_BINARIES)
        assert write_notices(layout, demo_notices, [], crates) == 3
        readme = (layout / THIRD_PARTY / "README.txt").read_text(encoding="utf-8")
        assert "demo-crate 1.2.3: MIT; https://example.test/demo" in readme, readme
        # M2: one text file instead of about 1050 small ones that every program start had to hash; equal texts once
        assert sorted(p.name for p in (layout / THIRD_PARTY).rglob("*")) == [NOTICES_FILE, "README.txt"]
        notices = (layout / THIRD_PARTY / NOTICES_FILE).read_text(encoding="utf-8")
        assert "MIT crate" in notices and "Notice text" in notices and "// license" not in notices, notices
        assert "demo-crate-1.2.3/lib.rs" not in readme and "demo-crate-1.2.3/NOTICE: text " in readme, readme
        (crate_dir / "COPYING").write_bytes(b"MIT crate\r\n")
        crates[("demo-crate", "1.2.3")][2].append("COPYING")
        write_notices(layout, demo_notices, [], crates)
        notices = (layout / THIRD_PARTY / NOTICES_FILE).read_text(encoding="utf-8")
        assert notices.count("MIT crate") == 1 and "demo-crate-1.2.3/COPYING" in notices, notices
    print("release_layout self-test ok")


if __name__ == "__main__":
    if "--self-test" in sys.argv:
        _self_test()
    else:
        sys.exit(__doc__)
