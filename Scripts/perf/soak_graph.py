# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
"""Graphs and summary for br_soak.ps1 CSVs.

One PNG per run (memory, CPU, GPU engine use, system memory over time), one comparison PNG
across runs, and summary.md with per-process peak / median / p95 figures, restarts and
logging gaps. A run is one (label, build) pair from the CSV rows, or one --window.

    python Scripts/perf/soak_graph.py CSV_OR_DIR... [--out DIR] [--window NAME=START..END ...]

START and END are "YYYY-MM-DD HH:MM[:SS]"; an empty side means open. Needs matplotlib and numpy.
Works with old CSVs (no gpucomp / gpuded columns) and new ones.
"""

from __future__ import annotations

import argparse
import csv
import glob
import os
import sys
from dataclasses import dataclass, field

import numpy as np

import matplotlib

matplotlib.use("Agg")
import matplotlib.dates as mdates  # noqa: E402
import matplotlib.pyplot as plt  # noqa: E402

ROLES = ("agent", "worker", "ui", "mcp")
ROLE_COLOR = {"agent": "#1f77b4", "worker": "#d62728", "ui": "#2ca02c", "mcp": "#9467bd"}
PER_ROLE = ("n", "pid", "cpu", "ws_mb", "wsp_mb", "priv_mb", "handles", "threads",
            "gpu3d", "gpuvid", "gpucomp", "gpuded_mb", "gpushr_mb")
SYS = ("sys_cpu", "sys_avail_mb", "sys_commit_mb", "sys_commit_limit_mb",
       "total_cpu", "total_ws_mb", "total_priv_mb")
MAX_POINTS = 3000


@dataclass
class Run:
    name: str
    t: np.ndarray                       # datetime64[ms]
    cols: dict[str, np.ndarray] = field(default_factory=dict)  # float, NaN = empty

    def has(self, key: str) -> bool:
        a = self.cols.get(key)
        return a is not None and bool(np.isfinite(a).any())


def expand(inputs: list[str]) -> list[str]:
    files: list[str] = []
    for item in inputs:
        if os.path.isdir(item):
            files += sorted(glob.glob(os.path.join(item, "*.csv")))
        elif any(c in item for c in "*?["):
            files += sorted(glob.glob(item))
        else:
            files.append(item)
    if not files:
        sys.exit("no CSV files found")
    return files


def to_float(col: list[str]) -> np.ndarray:
    a = np.array(col, dtype=object)
    a[a == ""] = "nan"
    return a.astype(float)


def read_file(path: str):
    """Return (times, keys, {col: float array}) for the complete rows of one CSV."""
    with open(path, newline="", encoding="utf-8-sig") as f:
        r = csv.reader(f)
        header = next(r, None)
        if not header:
            return None
        rows = [row for row in r if len(row) == len(header) and len(row[0]) >= 19]  # drop a killed logger's partial line
    if not rows:
        return None
    cols = list(zip(*rows))
    il, ib = header.index("label"), header.index("build")
    keys = np.array([f"{a} {b}".strip() for a, b in zip(cols[il], cols[ib])], dtype=object)
    t = np.array([s.replace(" ", "T") for s in cols[0]], dtype="datetime64[ms]")
    data = {h: to_float(list(cols[i])) for i, h in enumerate(header)
            if h in SYS or any(h == f"{ro}_{k}" for ro in ROLES for k in PER_ROLE)}
    return t, keys, data


def load(files: list[str], windows: list[tuple[str, str, str]]) -> list[Run]:
    parts = [p for p in (read_file(f) for f in files) if p]
    if not parts:
        return []
    names = sorted({h for _, _, d in parts for h in d})
    t = np.concatenate([p[0] for p in parts])
    keys = np.concatenate([p[1] for p in parts])
    data = {h: np.concatenate([p[2].get(h, np.full(len(p[0]), np.nan)) for p in parts]) for h in names}
    idx = np.argsort(t, kind="stable")
    t, keys = t[idx], keys[idx]
    data = {h: a[idx] for h, a in data.items()}

    masks: list[tuple[str, np.ndarray]] = []
    if windows:
        for name, a, b in windows:
            m = np.ones(len(t), bool)
            if a:
                m &= t >= np.datetime64(a.replace(" ", "T"), "ms")
            if b:
                m &= t < np.datetime64(b.replace(" ", "T"), "ms")
            masks.append((name, m))
    else:
        for k in dict.fromkeys(keys):
            masks.append((k, keys == k))
    runs = []
    for name, m in masks:
        if m.any():
            runs.append(Run(name, t[m], {h: a[m] for h, a in data.items()}))
    return runs


def bucket(t: np.ndarray, y: np.ndarray, fn=np.nanmean):
    """Downsample to at most MAX_POINTS points (fn per bucket), NaN buckets dropped."""
    n = len(t)
    if n <= MAX_POINTS:
        ok = np.isfinite(y)
        return t[ok], y[ok]
    edges = np.linspace(0, n, MAX_POINTS + 1).astype(int)
    tt, yy = [], []
    for a, b in zip(edges[:-1], edges[1:]):
        seg = y[a:b]
        if b > a and np.isfinite(seg).any():
            tt.append(t[(a + b) // 2])
            yy.append(fn(seg))
    return np.array(tt), np.array(yy)


def pct(a: np.ndarray, q: float) -> float:
    a = a[np.isfinite(a)]
    return float(np.percentile(a, q)) if a.size else float("nan")


def fmt(v: float, d: int = 0) -> str:
    return "-" if not np.isfinite(v) else f"{v:,.{d}f}"


def restarts(run: Run, role: str) -> list[tuple[str, int, int]]:
    pid = run.cols.get(f"{role}_pid")
    if pid is None:
        return []
    out, last = [], None
    for i, p in enumerate(pid):
        if not np.isfinite(p) or p == 0:
            continue
        if last is not None and p != last:
            out.append((str(run.t[i])[:19].replace("T", " "), int(last), int(p)))
        last = p
    return out


def gaps(run: Run) -> list[tuple[str, float]]:
    if len(run.t) < 3:
        return []
    d = np.diff(run.t).astype("timedelta64[ms]").astype(float) / 1000
    limit = max(5.0, 10 * float(np.median(d)))
    return [(str(run.t[i])[:19].replace("T", " "), float(d[i])) for i in np.nonzero(d > limit)[0]]


def summary(run: Run) -> str:
    dur_h = (run.t[-1] - run.t[0]).astype("timedelta64[s]").astype(float) / 3600 if len(run.t) else 0
    med_iv = float(np.median(np.diff(run.t).astype(float))) if len(run.t) > 2 else float("nan")
    lines = [f"## {run.name}", "",
             f"{str(run.t[0])[:19].replace('T', ' ')} to {str(run.t[-1])[:19].replace('T', ' ')}, "
             f"{dur_h:.2f} h, {len(run.t):,} samples, median interval {fmt(med_iv)} ms.", "",
             "| Process | Present | WS median | WS p95 | WS peak | Private median | Private p95 | Private peak | "
             "CPU mean | CPU p95 | CPU peak | Handles peak | Threads peak |",
             "|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for ro in ROLES:
        n = run.cols.get(f"{ro}_n")
        if n is None or not np.nansum(n):
            continue
        ws, pr, cpu = (run.cols.get(f"{ro}_{k}") for k in ("ws_mb", "priv_mb", "cpu"))
        h, th = run.cols.get(f"{ro}_handles"), run.cols.get(f"{ro}_threads")
        present = float(np.mean(np.nan_to_num(n) > 0)) * 100
        lines.append(
            f"| {ro} | {present:.0f} % | {fmt(pct(ws, 50))} | {fmt(pct(ws, 95))} | {fmt(np.nanmax(ws))} | "
            f"{fmt(pct(pr, 50))} | {fmt(pct(pr, 95))} | {fmt(np.nanmax(pr))} | "
            f"{fmt(np.nanmean(cpu), 1)} | {fmt(pct(cpu, 95), 1)} | {fmt(np.nanmax(cpu), 1)} | "
            f"{fmt(np.nanmax(h)) if h is not None else '-'} | {fmt(np.nanmax(th)) if th is not None else '-'} |")
    lines += ["", "Memory in MB, CPU in % of all cores.", ""]
    sc, av, cm = (run.cols.get(k) for k in ("sys_cpu", "sys_avail_mb", "sys_commit_mb"))
    if sc is not None:
        lines.append(f"System: CPU mean {fmt(np.nanmean(sc), 1)} %, p95 {fmt(pct(sc, 95), 1)} %; "
                     f"available memory median {fmt(pct(av, 50))} MB, min {fmt(np.nanmin(av))} MB; "
                     f"commit median {fmt(pct(cm, 50))} MB, peak {fmt(np.nanmax(cm))} MB.")
    gpu = []
    for ro in ROLES:
        for k in ("gpu3d", "gpuvid", "gpucomp"):
            if run.has(f"{ro}_{k}"):
                a = run.cols[f"{ro}_{k}"]
                gpu.append(f"{ro} {k[3:]} mean {fmt(np.nanmean(a), 1)} % / peak {fmt(np.nanmax(a), 1)} %")
    for ro in ROLES:
        if run.has(f"{ro}_gpushr_mb"):
            g = run.cols[f"{ro}_gpushr_mb"] + np.nan_to_num(run.cols.get(f"{ro}_gpuded_mb", 0))
            gpu.append(f"{ro} GPU/NPU memory (dedicated+shared) median {fmt(pct(g, 50))} MB / peak {fmt(np.nanmax(g))} MB")
    if gpu:
        lines.append("GPU (engine use in % of one engine): " + "; ".join(gpu) + ".")
    for ro in ROLES:
        rs = restarts(run, ro)
        if rs:
            lines.append(f"{ro} PID changes: " + ", ".join(f"{t} {a}->{b}" for t, a, b in rs) + ".")
        n = run.cols.get(f"{ro}_n")
        if n is not None and np.nanmax(n) > 1:
            lines.append(f"{ro}: more than one process in {int(np.nansum(n > 1)):,} samples.")
    g = gaps(run)
    if g:
        lines.append(f"Logging gaps ({len(g)}): " + ", ".join(f"{t} {s:,.0f} s" for t, s in g[:10])
                     + (" ..." if len(g) > 10 else "") + ".")
    return "\n".join(lines) + "\n"


def time_axis(ax, run: Run) -> None:
    span_h = (run.t[-1] - run.t[0]).astype("timedelta64[s]").astype(float) / 3600 if len(run.t) else 0
    fmt_s = "%H:%M" if span_h <= 24 else "%m-%d %H:%M"
    ax.xaxis.set_major_formatter(mdates.DateFormatter(fmt_s))
    ax.grid(alpha=0.3)


def plot_run(run: Run, path: str) -> None:
    fig, axs = plt.subplots(4, 1, figsize=(14, 13), sharex=True)
    tt = run.t

    ax = axs[0]
    for ro in ROLES:
        if not run.has(f"{ro}_ws_mb"):
            continue
        for k, ls, lab in (("ws_mb", "-", "working set"), ("priv_mb", "--", "private bytes")):
            x, y = bucket(tt, run.cols[f"{ro}_{k}"], np.nanmax)
            ax.plot(x, y, ls, color=ROLE_COLOR[ro], lw=1.2, label=f"{ro} {lab}")
    ax.set_ylabel("MB")
    ax.set_title(f"{run.name}: process memory (max per bucket)")
    ax.legend(loc="upper left", fontsize=8, ncol=4)

    ax = axs[1]
    for ro in ROLES:
        if run.has(f"{ro}_cpu"):
            x, y = bucket(tt, run.cols[f"{ro}_cpu"])
            ax.plot(x, y, color=ROLE_COLOR[ro], lw=1, label=ro)
    if run.has("sys_cpu"):
        x, y = bucket(tt, run.cols["sys_cpu"])
        ax.plot(x, y, color="#777", lw=0.8, alpha=0.7, label="system")
    ax.set_ylabel("% of all cores")
    ax.set_title("CPU (mean per bucket)")
    ax.legend(loc="upper left", fontsize=8, ncol=5)

    ax = axs[2]
    drawn = False
    for ro in ROLES:
        for k, ls in (("gpu3d", "-"), ("gpuvid", ":"), ("gpucomp", "--")):
            if run.has(f"{ro}_{k}"):
                x, y = bucket(tt, run.cols[f"{ro}_{k}"])
                ax.plot(x, y, ls, color=ROLE_COLOR[ro], lw=1, label=f"{ro} {k[3:]}")
                drawn = True
    ax.set_ylabel("% of one engine")
    ax.set_title("GPU engine use (mean per bucket)")
    if drawn:
        ax.legend(loc="upper left", fontsize=8, ncol=6)
    else:
        ax.text(0.5, 0.5, "no GPU samples", transform=ax.transAxes, ha="center", color="#777")

    ax = axs[3]
    for k, c, lab in (("sys_avail_mb", "#17becf", "available"), ("sys_commit_mb", "#ff7f0e", "committed"),
                      ("total_priv_mb", "#d62728", "BR private (agent+worker+ui)")):
        if run.has(k):
            x, y = bucket(tt, run.cols[k])
            ax.plot(x, y, color=c, lw=1.2, label=lab)
    for ro in ROLES:
        if run.has(f"{ro}_gpushr_mb") or run.has(f"{ro}_gpuded_mb"):
            g = np.nan_to_num(run.cols.get(f"{ro}_gpushr_mb", 0)) + np.nan_to_num(run.cols.get(f"{ro}_gpuded_mb", 0))
            g[~np.isfinite(run.cols[f"{ro}_gpushr_mb"])] = np.nan
            x, y = bucket(tt, g)
            ax.plot(x, y, ":", color=ROLE_COLOR[ro], lw=1.2, label=f"{ro} GPU/NPU memory")
    if run.has("sys_commit_limit_mb"):
        ax.axhline(np.nanmax(run.cols["sys_commit_limit_mb"]), color="#ff7f0e", ls=":", lw=1, label="commit limit")
    ax.set_ylabel("MB")
    ax.set_title("System memory")
    ax.legend(loc="upper left", fontsize=8, ncol=4)

    for a in axs:
        time_axis(a, run)
    fig.tight_layout()
    fig.savefig(path, dpi=110)
    plt.close(fig)


def plot_compare(runs: list[Run], path: str) -> None:
    fig = plt.figure(figsize=(14, 11))
    gs = fig.add_gridspec(3, 2)
    names = [r.name for r in runs]
    x = np.arange(len(runs))

    for col, (k, title) in enumerate((("priv_mb", "Private bytes, median (p95 whisker)"),
                                      ("ws_mb", "Working set, median (p95 whisker)"))):
        ax = fig.add_subplot(gs[0, col])
        w = 0.8 / len(ROLES)
        for i, ro in enumerate(ROLES):
            med = [pct(r.cols.get(f"{ro}_{k}", np.array([np.nan])), 50) for r in runs]
            p95 = [pct(r.cols.get(f"{ro}_{k}", np.array([np.nan])), 95) for r in runs]
            if not np.isfinite(med).any():
                continue
            err = np.clip(np.nan_to_num(np.array(p95) - np.array(med)), 0, None)
            ax.bar(x + (i - 1.5) * w, np.nan_to_num(med), w, yerr=[np.zeros_like(err), err], capsize=2,
                   color=ROLE_COLOR[ro], label=ro)
        ax.set_xticks(x, names, rotation=20, ha="right", fontsize=8)
        ax.set_ylabel("MB")
        ax.set_title(title)
        ax.legend(fontsize=8)
        ax.grid(axis="y", alpha=0.3)

    ax = fig.add_subplot(gs[1, 0])
    w = 0.8 / len(ROLES)
    for i, ro in enumerate(ROLES):
        mean = [np.nanmean(r.cols[f"{ro}_cpu"]) if r.has(f"{ro}_cpu") else np.nan for r in runs]
        if np.isfinite(mean).any():
            ax.bar(x + (i - 1.5) * w, np.nan_to_num(mean), w, color=ROLE_COLOR[ro], label=ro)
    ax.set_xticks(x, names, rotation=20, ha="right", fontsize=8)
    ax.set_ylabel("% of all cores")
    ax.set_title("CPU, mean")
    ax.legend(fontsize=8)
    ax.grid(axis="y", alpha=0.3)

    ax = fig.add_subplot(gs[1, 1])
    for r in runs:
        if r.has("sys_avail_mb"):
            ax.bar(r.name, pct(r.cols["sys_avail_mb"], 50), color="#17becf")
    ax.set_xticks(x, names, rotation=20, ha="right", fontsize=8)
    ax.set_ylabel("MB")
    ax.set_title("System available memory, median")
    ax.grid(axis="y", alpha=0.3)

    ax = fig.add_subplot(gs[2, :])
    for r in runs:
        if not r.has("total_priv_mb"):
            continue
        mins = (r.t - r.t[0]).astype("timedelta64[ms]").astype(float) / 60000
        xx, yy = bucket(mins, r.cols["total_priv_mb"])
        ax.plot(xx, yy, lw=1.2, label=r.name)
    ax.set_xlabel("minutes from run start")
    ax.set_ylabel("MB")
    ax.set_title("BR private bytes (agent+worker+ui) over the run")
    ax.legend(fontsize=8)
    ax.grid(alpha=0.3)

    fig.tight_layout()
    fig.savefig(path, dpi=110)
    plt.close(fig)


def safe(name: str) -> str:
    return "".join(c if c.isalnum() or c in "-_." else "_" for c in name).strip("_") or "run"


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("inputs", nargs="+", help="CSV files, directories or globs")
    ap.add_argument("--out", default="soak-graphs", help="output directory (default soak-graphs)")
    ap.add_argument("--window", action="append", default=[], metavar="NAME=START..END",
                    help="make a run from a time window instead of the label/build columns (repeatable)")
    a = ap.parse_args()

    windows = []
    for w in a.window:
        name, _, span = w.partition("=")
        start, _, end = span.partition("..")
        windows.append((name.strip(), start.strip(), end.strip()))

    runs = load(expand(a.inputs), windows)
    if not runs:
        sys.exit("no rows")
    os.makedirs(a.out, exist_ok=True)
    parts = ["# Soak summary", ""]
    for r in runs:
        png = os.path.join(a.out, safe(r.name) + ".png")
        plot_run(r, png)
        parts.append(summary(r))
        parts.append(f"Graph: {os.path.basename(png)}\n")
        print(f"{r.name}: {len(r.t):,} rows -> {png}")
    if len(runs) > 1:
        plot_compare(runs, os.path.join(a.out, "compare.png"))
        parts.append("Comparison graph: compare.png\n")
    with open(os.path.join(a.out, "summary.md"), "w", encoding="utf-8") as f:
        f.write("\n".join(parts))
    print(f"summary -> {os.path.join(a.out, 'summary.md')}")


if __name__ == "__main__":
    main()
