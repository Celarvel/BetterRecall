# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
r"""Third-party native DLLs the Rust exes load, taken from pinned NuGet packages (0.4.3: no .NET SDK needed).

Each package is pinned by id, version and the SHA-512 of its .nupkg (the value NuGet stores in
<id>.<version>.nupkg.sha512). The .nupkg comes from the local NuGet cache (NUGET_PACKAGES, else
%USERPROFILE%\.nuget\packages) or is downloaded from nuget.org into artifacts\nuget\; either way its
hash is checked before a single file is used, and files are read from the .nupkg itself, never
from an unpacked folder.

Native pieces kept in the repo (native\: libvpl, AVIF and JPEG XL codecs, with their licence files)
and the optional OpenVINO GenAI runtime staged by Scripts\models\stage_genai_runtime.py
(artifacts\native\openvino-genai\) are copied by stage().

Usage: python Scripts/native_deps.py --list | --stage <layout dir> | --self-test
"""
import argparse
import base64
import hashlib
import io
import os
import re
import shutil
import sys
import urllib.request
import zipfile
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPO_NATIVE = ROOT / "native"
GENAI_DIR = ROOT / "artifacts" / "native" / "openvino-genai"
DOWNLOAD_DIR = ROOT / "artifacts" / "nuget"
FEED = "https://api.nuget.org/v3-flatcontainer"
NOTICE_WORDS = ("license", "licence", "notice", "copying", "copyright")


@dataclass(frozen=True)
class Package:
    id: str
    version: str
    sha512: str  # base64, as in <id>.<version>.nupkg.sha512
    # (path inside the .nupkg, layout subfolder: "" = install root, "worker" = worker\)
    files: tuple[tuple[str, str], ...] = field(default_factory=tuple)

    @property
    def file_name(self) -> str:
        return f"{self.id.lower()}.{self.version.lower()}.nupkg"


_OV = "runtimes/win-x64/native/"
PACKAGES: tuple[Package, ...] = (
    # Encrypted store (SQLite3 Multiple Ciphers, MIT), loaded by br-core.
    Package("SQLite3MC.PCLRaw.lib", "2.6.1",
            "B0gEwsNYnmxOTjzUBjUFPAp9gTIjTz2RO49l+VLwQYuyCz+N7hG/2AI/GiTElHtI2KsCPfFSv4fRE58de9hfcw==",
            (("runtimes/win-x64/native/sqlite3mc.dll", ""),)),
    # Skia (BSD-3-Clause) for WebP and JPEG keyframes, loaded by br-agent.
    Package("SkiaSharp.NativeAssets.Win32", "3.119.1",
            "LCeUHCQ6CH7Yob2U194W77PhUgUO/VB1bFA0PyWRkPcyBOh5qF8lo0Z9qvYLFS5ltvtVqApZ4V4f6au2UOi8sQ==",
            (("runtimes/win-x64/native/libSkiaSharp.dll", ""),)),
    # ONNX Runtime with the CPU and DirectML execution providers (MIT), loaded by br-worker.
    Package("Microsoft.ML.OnnxRuntime.DirectML", "1.24.4",
            "ZjOyv495vhfVXoTJp2utRyn8ir1TFIvCj0B9JP8QZGBXS0oFx+lY7ZCZqSdnVShQX6EtxYi2T3VOtYXcmBTV4A==",
            (("runtimes/win-x64/native/onnxruntime.dll", "worker"),
             ("runtimes/win-x64/native/onnxruntime_providers_shared.dll", "worker"))),
    Package("Microsoft.AI.DirectML", "1.15.4",
            "/edn9WkEq8kP1T9l2HKckYq39uPF4ezdR5kI/AK0U1zysIYPerKsubcx1suAm3LD1dTQKFP7j16gIqR7xE7yhQ==",
            (("bin/x64-win/DirectML.dll", "worker"),)),
    Package("Microsoft.Windows.AI.MachineLearning", "2.6.93",
            "8OfKwHKwTYiXhAY0I6QtIdb3xIbUpqtHObXch/FyZXIM0T31i/Ru19LA6v9O0Ipef7Z9WoiBwNInaZBxMzXUgA==",
            (("runtimes/win-x64/native/Microsoft.Windows.AI.MachineLearning.dll", "worker"),)),
    # Intel OpenVINO runtime (Apache-2.0), loaded by br-worker. Only the IR and ONNX frontends ship.
    Package("OpenVINO.runtime.win", "2026.4.1",
            "efe6EaVQYBITOt4ATPUtY251fbml1uDlFVOnvV5iXv6LsxK3NOzlC1FmTe1uUQ9Zam9rMJpwm84uAoJbz5XQgg==",
            tuple((_OV + f, "worker") for f in (
                "openvino.dll", "openvino_c.dll", "openvino_auto_batch_plugin.dll", "openvino_auto_plugin.dll",
                "openvino_hetero_plugin.dll", "openvino_intel_cpu_plugin.dll", "openvino_intel_gpu_plugin.dll",
                "openvino_intel_npu_compiler.dll", "openvino_intel_npu_compiler_loader.dll",
                "openvino_intel_npu_plugin.dll", "openvino_intel_npu_vm_runtime.dll", "openvino_ir_frontend.dll",
                "openvino_onnx_frontend.dll", "tbb12.dll", "tbbbind_2_5.dll", "tbbmalloc.dll",
                "tbbmalloc_proxy.dll"))),
)

# Repo-kept native files (native\) and where they go. Licence files go to the root too (as before).
REPO_FILES: tuple[tuple[str, str], ...] = (
    ("libvpl.dll", ""), ("libvpl.LICENSE.txt", ""),
    ("avif.dll", ""), ("jxl.dll", ""), ("jxl_cms.dll", ""), ("jxl_threads.dll", ""), ("codecs.LICENSE.txt", ""),
)


def _cache_dirs() -> list[Path]:
    dirs = []
    if os.environ.get("NUGET_PACKAGES"):
        dirs.append(Path(os.environ["NUGET_PACKAGES"]))
    dirs.append(Path(os.environ.get("USERPROFILE", str(Path.home()))) / ".nuget" / "packages")
    return dirs


def _sha512_b64(data: bytes) -> str:
    return base64.b64encode(hashlib.sha512(data).digest()).decode("ascii")


def nupkg_bytes(pkg: Package, allow_download: bool = True) -> bytes:
    """The package's .nupkg, hash-checked. Cache first, then nuget.org (saved under artifacts\\nuget)."""
    cands = [d / pkg.id.lower() / pkg.version.lower() / pkg.file_name for d in _cache_dirs()]
    cands.append(DOWNLOAD_DIR / pkg.file_name)
    for c in cands:
        if c.is_file():
            data = c.read_bytes()
            if _sha512_b64(data) == pkg.sha512:
                return data
            print(f"native_deps: {c} does not match the pinned hash, ignored", file=sys.stderr)
    if not allow_download:
        raise SystemExit(f"native_deps: {pkg.id} {pkg.version} not in the NuGet cache")
    url = f"{FEED}/{pkg.id.lower()}/{pkg.version.lower()}/{pkg.file_name}"
    print(f"native_deps: downloading {url}", flush=True)
    with urllib.request.urlopen(url, timeout=120) as r:
        data = r.read()
    if _sha512_b64(data) != pkg.sha512:
        raise SystemExit(f"native_deps: {url} does not match the pinned SHA-512")
    DOWNLOAD_DIR.mkdir(parents=True, exist_ok=True)
    (DOWNLOAD_DIR / pkg.file_name).write_bytes(data)
    return data


def is_notice(name: str) -> bool:
    """Top-level or one-folder-deep licence/notice file of a package."""
    p = Path(name)
    if len(p.parts) > 2 or p.suffix.lower() in {".dll", ".exe", ".so", ".xml", ".json", ".targets", ".props", ".ps1", ".cs"}:
        return False
    return any(w in p.name.lower() for w in NOTICE_WORDS)


def nuspec_info(z: zipfile.ZipFile) -> dict:
    info = {}
    spec = next((n for n in z.namelist() if n.endswith(".nuspec") and "/" not in n), None)
    if spec:
        text = z.read(spec).decode("utf-8", errors="replace")
        for tag in ("license", "licenseUrl", "copyright", "projectUrl", "authors"):
            m = re.search(rf"<{tag}(?:\s[^>]*)?>(.*?)</{tag}>", text, re.S)
            if m:
                info[tag] = " ".join(m.group(1).split())
    return info


def stage(layout: Path, subdirs: set[str] | None = None, allow_download: bool = True) -> list[Path]:
    """Copies the pinned native DLLs and the repo native files into the layout, only for the given layout
    subfolders ("" = install root for the agent, "worker"; None = all). Returns the files written."""
    want = (lambda sub: True) if subdirs is None else (lambda sub: sub in subdirs)
    written = []
    for pkg in PACKAGES:
        if not any(want(sub) for _, sub in pkg.files):
            continue
        with zipfile.ZipFile(io.BytesIO(nupkg_bytes(pkg, allow_download))) as z:
            names = set(z.namelist())
            for inner, sub in pkg.files:
                if not want(sub):
                    continue
                if inner not in names:
                    raise SystemExit(f"native_deps: {inner} missing from {pkg.id} {pkg.version}")
                dest = layout / sub / Path(inner).name
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(z.read(inner))
                written.append(dest)
    for name, sub in REPO_FILES:
        if not want(sub):
            continue
        src = REPO_NATIVE / name
        if not src.is_file():
            raise SystemExit(f"native_deps: {src} missing")
        dest = layout / sub / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dest)
        written.append(dest)
    if GENAI_DIR.is_dir() and want("worker"):
        for dll in sorted(GENAI_DIR.glob("*.dll")):
            dest = layout / "worker" / dll.name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(dll, dest)
            written.append(dest)
    return written


def write_package_notices(dest: Path, allow_download: bool = True) -> list[str]:
    """Copies each package's licence/notice files to dest/<id>-<version>/; returns README lines."""
    lines = []
    for pkg in sorted(PACKAGES, key=lambda p: p.id.lower()):
        with zipfile.ZipFile(io.BytesIO(nupkg_bytes(pkg, allow_download))) as z:
            info = nuspec_info(z)
            licence = info.get("license") or info.get("licenseUrl") or "see package"
            lines.append(f"{pkg.id} {pkg.version}: {licence}" + (f"; {info['copyright']}" if info.get("copyright") else "")
                         + (f"; {info['projectUrl']}" if info.get("projectUrl") else ""))
            for n in sorted(z.namelist()):
                if n.endswith("/") or not is_notice(n):
                    continue
                target = dest / f"{pkg.id}-{pkg.version}" / Path(n).name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(z.read(n))
                lines.append(f"    {target.relative_to(dest).as_posix()}")
    # Sweep 12 Ec3: the GenAI runtime (artifacts/native/openvino-genai, Scripts/models/
    # stage_genai_runtime.py) is Apache-2.0 like OpenVINO; name it and point at that licence text.
    genai = sorted(p.name for p in GENAI_DIR.glob("*.dll")) if GENAI_DIR.is_dir() else []
    if genai:
        lines.append("OpenVINO GenAI and OpenVINO Tokenizers (Intel, same release as OpenVINO): Apache-2.0; "
                     "licence text as in the OpenVINO.runtime.win folder; " + ", ".join(genai))
    return lines


def repo_notice_files() -> list[Path]:
    """Licence files of native pieces kept in the repo and of the staged GenAI runtime."""
    found = sorted(p for p in REPO_NATIVE.glob("*") if p.is_file() and is_notice(p.name))
    if GENAI_DIR.is_dir():
        found += sorted(p for p in GENAI_DIR.rglob("*") if p.is_file() and is_notice(p.name))
    return found


def _self_test() -> None:
    global PACKAGES, REPO_FILES
    import tempfile
    assert is_notice("LICENSE.txt") and is_notice("licenses/NOTICE.txt") and not is_notice("lib/net8/License.dll")
    assert not is_notice("a/b/LICENSE.txt")
    assert len({p.id for p in PACKAGES}) == len(PACKAGES)
    assert all(len(base64.b64decode(p.sha512)) == 64 for p in PACKAGES)
    # A fake package: hash check, file extraction, notices.
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("demo.nuspec", "<package><metadata><license type=\"expression\">MIT</license>"
                                  "<copyright>(c) Demo</copyright></metadata></package>")
        z.writestr("LICENSE.txt", "MIT demo")
        z.writestr("runtimes/win-x64/native/demo.dll", b"MZ")
    data = buf.getvalue()
    pkg = Package("Demo.Pkg", "1.0.0", _sha512_b64(data), (("runtimes/win-x64/native/demo.dll", "worker"),))
    scratch = Path(r"K:\scratch") if Path(r"K:\scratch").is_dir() else None
    with tempfile.TemporaryDirectory(dir=scratch) as td:
        t = Path(td)
        cache = t / "cache"
        (cache / "demo.pkg" / "1.0.0").mkdir(parents=True)
        (cache / "demo.pkg" / "1.0.0" / pkg.file_name).write_bytes(data)
        old = os.environ.get("NUGET_PACKAGES")
        os.environ["NUGET_PACKAGES"] = str(cache)
        saved = (PACKAGES, REPO_FILES)
        try:
            PACKAGES, REPO_FILES = (pkg,), ()
            out = t / "layout"
            assert stage(out, {""}, allow_download=False) == [] and not (out / "worker").exists()
            written = stage(out, allow_download=False)
            assert (out / "worker" / "demo.dll").read_bytes() == b"MZ" and len(written) >= 1
            lines = write_package_notices(t / "lic", allow_download=False)
            assert lines[0] == "Demo.Pkg 1.0.0: MIT; (c) Demo", lines
            assert (t / "lic" / "Demo.Pkg-1.0.0" / "LICENSE.txt").read_text(encoding="utf-8") == "MIT demo"
            # A cached file with the wrong hash is refused.
            (cache / "demo.pkg" / "1.0.0" / pkg.file_name).write_bytes(data + b"x")
            try:
                nupkg_bytes(pkg, allow_download=False)
                raise AssertionError("tampered package accepted")
            except SystemExit:
                pass
        finally:
            PACKAGES, REPO_FILES = saved
            if old is None:
                os.environ.pop("NUGET_PACKAGES", None)
            else:
                os.environ["NUGET_PACKAGES"] = old
    print("native_deps self-test ok")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--list", action="store_true")
    ap.add_argument("--stage", metavar="LAYOUT")
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args()
    if a.self_test:
        _self_test()
    elif a.list:
        for p in PACKAGES:
            print(f"{p.id} {p.version}")
            for inner, sub in p.files:
                print(f"    {inner} -> {sub or '.'}")
    elif a.stage:
        for f in stage(Path(a.stage)):
            print(f)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
