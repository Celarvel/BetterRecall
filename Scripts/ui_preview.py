# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel

"""Partial build + UI preview: builds only br-ui, runs it in mock mode (demo data, no agent, no store) inside
Windows Sandbox and saves one PNG per requested screen. The UI never runs on the host.

usage: python Scripts/ui_preview.py [--skip-build] [--work K:/scratch/br-uipreview] [--timeout 300]
                                    [--shot NAME=ARGS ...]
Every shot gets --mock-capturable (the UI otherwise hides itself from capture).
Default shots: Settings > Redaction, Settings > Privacy, onboarding page 3 (Private information).
ARGS are br-ui flags, e.g. --shot "home-light=--mock --page home --mock-theme light".
PNGs land in <work>/out/<name>.png, with <work>/out/results.json listing each shot.
"""
import argparse
import json
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UI_EXE = "BetterRecall.UI.exe"

DEFAULT_SHOTS = [
    ("settings-redaction", "--mock --page settings:redaction"),
    ("settings-privacy", "--mock --page settings:privacy"),
    ("onboarding-privacy", "--mock-onboarding 3"),
]

SANDBOX_PS1 = r"""
$ErrorActionPreference = 'Continue'
$in = 'C:\Preview\in'
$out = 'C:\Preview\out'
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
public static class Shot {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
    [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr v);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int s);
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    public static int Count;
    public static IntPtr Largest(int pid) {
        IntPtr best = IntPtr.Zero; long area = 0; Count = 0;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p != (uint)pid) return true;
            Count++;
            if (!IsWindowVisible(h)) return true;
            RECT r; if (!GetWindowRect(h, out r)) return true;
            long a = (long)(r.R - r.L) * (r.B - r.T);
            if (a > area) { area = a; best = h; }
            return true;
        }, IntPtr.Zero);
        return best;
    }
    public static void Init() { SetProcessDpiAwarenessContext(new IntPtr(-4)); }
    public static bool Save(IntPtr h, string path) {
        RECT w; if (!GetWindowRect(h, out w)) return false;
        int width = w.R - w.L, height = w.B - w.T;
        if (width <= 0 || height <= 0) return false;
        using (var bmp = new Bitmap(width, height, PixelFormat.Format32bppArgb)) {
            using (var g = Graphics.FromImage(bmp)) {
                IntPtr dc = g.GetHdc();
                PrintWindow(h, dc, 2);
                g.ReleaseHdc(dc);
            }
            RECT f;
            Rectangle crop = new Rectangle(0, 0, width, height);
            if (DwmGetWindowAttribute(h, 9, out f, Marshal.SizeOf(typeof(RECT))) == 0)
                crop = Rectangle.Intersect(crop, new Rectangle(f.L - w.L, f.T - w.T, f.R - f.L, f.B - f.T));
            using (var c = bmp.Clone(crop, PixelFormat.Format32bppArgb)) c.Save(path, ImageFormat.Png);
        }
        return true;
    }
}
'@
[Shot]::Init()
$shots = Get-Content "$in\shots.json" -Raw | ConvertFrom-Json
$results = @()
foreach ($s in $shots) {
    $r = [ordered]@{ name = $s.name; args = $s.args; ok = $false; error = '' }
    try {
        $p = Start-Process -FilePath "$in\ui\BetterRecall.UI.exe" -ArgumentList $s.args -PassThru
        $deadline = (Get-Date).AddSeconds(30)
        $h = [IntPtr]::Zero
        while ((Get-Date) -lt $deadline) {
            if ($p.HasExited) { break }
            $h = [Shot]::Largest($p.Id)
            if ($h -ne [IntPtr]::Zero) { break }
            Start-Sleep -Milliseconds 300
        }
        if ($p.HasExited) {
            $r.error = "exited with code $($p.ExitCode)"
        } elseif ($h -eq [IntPtr]::Zero) {
            $r.error = "no visible window within 30 s ($([Shot]::Count) hidden windows)"
        } else {
            Start-Sleep -Seconds 4
            $h = [Shot]::Largest($p.Id)
            $r.ok = [Shot]::Save($h, "$out\$($s.name).png")
            if (-not $r.ok) { $r.error = 'capture failed' }
        }
    } catch {
        $r.error = $_.Exception.Message
    } finally {
        if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
        Start-Sleep -Milliseconds 500
    }
    $results += [pscustomobject]$r
}
$results | ConvertTo-Json -Depth 3 | Set-Content -Encoding UTF8 "$out\results.tmp"
Move-Item -Force "$out\results.tmp" "$out\results.json"
"""


def build_ui(build_dir: Path) -> Path:
    cmd = [sys.executable, str(ROOT / "Scripts" / "dev_build.py"), "--only", "UI", "--out", str(build_dir)]
    print(">", " ".join(cmd), flush=True)
    if subprocess.run(cmd, cwd=ROOT).returncode != 0:
        raise SystemExit("ui_preview: dev_build.py --only UI failed")
    exe = build_dir / "ui" / UI_EXE
    if not exe.is_file():
        raise SystemExit(f"ui_preview: {exe} missing after the build")
    return exe


def stage(work: Path, ui_dir: Path, shots: list[tuple[str, str]]) -> tuple[Path, Path]:
    in_dir, out_dir = work / "in", work / "out"
    if in_dir.exists():
        shutil.rmtree(in_dir)
    if out_dir.exists():
        shutil.rmtree(out_dir)
    shutil.copytree(ui_dir, in_dir / "ui")
    out_dir.mkdir(parents=True)
    shots = [(n, a if "--mock-capturable" in a else a + " --mock-capturable") for n, a in shots]
    (in_dir / "shots.json").write_text(json.dumps([{"name": n, "args": a} for n, a in shots]), encoding="utf-8")
    (in_dir / "run.ps1").write_text(SANDBOX_PS1, encoding="utf-8")
    return in_dir, out_dir


def config_xml(in_dir: Path, out_dir: Path) -> str:
    return f"""<Configuration>
  <VGpu>Default</VGpu>
  <Networking>Disable</Networking>
  <MemoryInMB>4096</MemoryInMB>
  <MappedFolders>
    <MappedFolder><HostFolder>{in_dir}</HostFolder><SandboxFolder>C:\\Preview\\in</SandboxFolder><ReadOnly>true</ReadOnly></MappedFolder>
    <MappedFolder><HostFolder>{out_dir}</HostFolder><SandboxFolder>C:\\Preview\\out</SandboxFolder><ReadOnly>false</ReadOnly></MappedFolder>
  </MappedFolders>
</Configuration>
"""


def run_sandbox(in_dir: Path, out_dir: Path, timeout_s: int) -> list[dict]:
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    start = subprocess.run(["wsb", "start", "--raw", "-c", config_xml(in_dir, out_dir)],
                           capture_output=True, text=True, creationflags=flags)
    if start.returncode != 0:
        raise SystemExit(f"wsb start failed ({start.returncode}): {start.stderr.strip() or start.stdout.strip()}")
    try:
        info = json.loads(start.stdout)
        sandbox_id = info.get("Id") or info.get("id")
    except json.JSONDecodeError:
        sandbox_id = start.stdout.strip()
    if not sandbox_id:
        raise SystemExit(f"wsb start returned no sandbox id: {start.stdout!r}")
    print(f"sandbox started: {sandbox_id}", flush=True)
    results = out_dir / "results.json"
    try:
        subprocess.Popen(["wsb", "connect", "--id", sandbox_id], stdout=subprocess.DEVNULL,
                         stderr=subprocess.DEVNULL, creationflags=flags)
        exec_cmd = ["wsb", "exec", "--id", sandbox_id, "-r", "ExistingLogin", "-c",
                    r"powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\Preview\in\run.ps1"]
        login_deadline = time.monotonic() + 180
        while True:
            proc = subprocess.Popen(exec_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                    creationflags=flags)
            try:
                out, err = proc.communicate(timeout=15)
            except subprocess.TimeoutExpired:
                break
            if proc.returncode == 0:
                break
            if time.monotonic() > login_deadline:
                raise SystemExit(f"wsb exec failed ({proc.returncode}): {(err or out).strip()}")
            time.sleep(5.0)
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline and not results.is_file():
            time.sleep(2.0)
        if not results.is_file():
            raise SystemExit(f"ui_preview: timed out after {timeout_s} s waiting for {results}")
        data = json.loads(results.read_text(encoding="utf-8-sig"))
        return data if isinstance(data, list) else [data]
    finally:
        subprocess.run(["wsb", "stop", "--id", sandbox_id], capture_output=True, text=True, creationflags=flags)


def parse_shot(raw: str) -> tuple[str, str]:
    name, sep, args = raw.partition("=")
    if not sep or not name.strip() or not args.strip():
        raise argparse.ArgumentTypeError(f"--shot expects NAME=ARGS (got {raw!r})")
    if any(c in name for c in '\\/:*?"<>| '):
        raise argparse.ArgumentTypeError(f"--shot name must be a plain file name (got {name!r})")
    return name.strip(), args.strip()


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--work", type=Path, default=Path("K:/scratch/br-uipreview"))
    ap.add_argument("--skip-build", action="store_true", help="reuse <work>/build/ui")
    ap.add_argument("--timeout", type=int, default=300)
    ap.add_argument("--shot", action="append", type=parse_shot, help="NAME=ARGS, repeatable")
    a = ap.parse_args()
    work = a.work.resolve()
    build_dir = work / "build"
    if a.skip_build:
        if not (build_dir / "ui" / UI_EXE).is_file():
            raise SystemExit(f"ui_preview: --skip-build but {build_dir / 'ui' / UI_EXE} is missing")
    else:
        build_ui(build_dir)
    in_dir, out_dir = stage(work, build_dir / "ui", a.shot or DEFAULT_SHOTS)
    results = run_sandbox(in_dir, out_dir, a.timeout)
    bad = [r for r in results if not r.get("ok")]
    for r in results:
        state = "ok" if r.get("ok") else f"FAILED: {r.get('error')}"
        print(f"{r.get('name')}: {state}  ({out_dir / (str(r.get('name')) + '.png')})")
    if bad:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
