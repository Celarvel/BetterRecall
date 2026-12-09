# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
"""Load generator for --selftest-capture-load (0.4.6 P8): plays a looping local video on
monitor 1 and changing scrolling text windows on monitors 2 and 3 for --minutes."""

from __future__ import annotations

import argparse
import ctypes
import ctypes.wintypes as wt
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tkinter as tk
from pathlib import Path


def enum_monitors() -> list[tuple[int, int, int, int]]:
    monitors: list[tuple[int, int, int, int]] = []
    if sys.platform != "win32":
        return [(0, 0, 1280, 720)]

    class RECT(ctypes.Structure):
        _fields_ = [("left", wt.LONG), ("top", wt.LONG), ("right", wt.LONG), ("bottom", wt.LONG)]

    MonitorEnumProc = ctypes.WINFUNCTYPE(wt.BOOL, wt.HMONITOR, wt.HDC, ctypes.POINTER(RECT), wt.LPARAM)

    def cb(_hmon, _hdc, rect_ptr, _lparam):
        r = rect_ptr.contents
        monitors.append((r.left, r.top, r.right - r.left, r.bottom - r.top))
        return True

    ctypes.windll.user32.EnumDisplayMonitors(0, 0, MonitorEnumProc(cb), 0)
    return monitors or [(0, 0, 1280, 720)]


def launch_video_window(video_path: Path, mon: tuple[int, int, int, int]) -> tuple[subprocess.Popen[bytes] | None, Path | None]:
    left, top, width, height = mon
    edge = shutil.which("msedge") or shutil.which("msedge.exe")
    for cand in (
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ):
        if edge is None and os.path.isfile(cand):
            edge = cand
    if edge is None:
        return None, None
    base_tmp = Path(r"K:\scratch") if Path(r"K:\scratch").is_dir() else Path(tempfile.gettempdir())
    tmp_dir = Path(tempfile.mkdtemp(prefix="br-load-video-", dir=base_tmp))
    html_path = tmp_dir / "video.html"
    uri = video_path.resolve().as_uri()
    html_path.write_text(
        f"""<!doctype html><html><body style="margin:0;background:#000;overflow:hidden">
<video src="{uri}" autoplay loop muted playsinline style="width:100vw;height:100vh;object-fit:contain"></video>
</body></html>""",
        encoding="utf-8",
    )
    proc = subprocess.Popen(
        [
            edge,
            f"--app={html_path.as_uri()}",
            f"--window-position={left},{top}",
            f"--window-size={width},{height}",
            f"--user-data-dir={tmp_dir / 'profile'}",
            "--no-first-run",
            "--disable-sync",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return proc, tmp_dir


def run_text_windows(monitors: list[tuple[int, int, int, int]], duration_s: float) -> None:
    if not monitors:
        time.sleep(duration_s)
        return
    root = tk.Tk()
    root.withdraw()
    widgets: list[tk.Text] = []
    for idx, (left, top, width, height) in enumerate(monitors):
        win = tk.Toplevel(root)
        win.title(f"BetterRecall Load Text Monitor {idx + 2}")
        win.geometry(f"{max(640, width - 40)}x{max(480, height - 40)}+{left + 20}+{top + 20}")
        txt = tk.Text(win, font=("Consolas", 14), wrap="word", bg="#111111", fg="#f0f0f0")
        txt.pack(fill="both", expand=True)
        widgets.append(txt)

    start = time.monotonic()
    tick = 0

    def step() -> None:
        nonlocal tick
        elapsed = time.monotonic() - start
        if elapsed >= duration_s:
            root.quit()
            return
        tick += 1
        lines = [
            f"BetterRecall load generator tick={tick} elapsed={elapsed:.1f}s "
            f"sample=line-{tick}-item-{row}"
            for row in range(1, 35)
        ]
        body = "\n".join(lines)
        for w in widgets:
            w.delete("1.0", "end")
            w.insert("1.0", body)
            w.see(f"{(tick % 20) + 1}.0")
        root.after(1000, step)

    root.after(50, step)
    root.mainloop()
    root.destroy()


def main() -> int:
    ap = argparse.ArgumentParser(description="0.4.6 P8 capture load generator")
    ap.add_argument("video", type=Path, help="Path to a local looping video file")
    ap.add_argument("--minutes", type=float, default=30.0, help="Duration in minutes")
    args = ap.parse_args()
    if not args.video.is_file():
        print(f"Video file not found: {args.video}", file=sys.stderr)
        return 2
    monitors = enum_monitors()
    proc, tmp_dir = launch_video_window(args.video, monitors[0])
    try:
        text_monitors = monitors[1:3] if len(monitors) > 1 else []
        if text_monitors:
            run_text_windows(text_monitors, args.minutes * 60.0)
        else:
            stopper = threading.Event()
            stopper.wait(args.minutes * 60.0)
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
        if tmp_dir is not None:
            shutil.rmtree(tmp_dir, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
