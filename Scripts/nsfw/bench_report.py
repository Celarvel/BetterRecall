# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Tables for bench_cnn.py CSVs. CNN thresholds per build: fp32/fp16 yes 0.7, border 0.8; int8 yes 0.45, border 0.65.
# "NSFW" = P(NSFW) >= yes; "blocked" = NSFW or P(borderline or NSFW) >= border.
# Baselines (bench_cnn.py --model baseline), each at its own default: Falconsai argmax (P >= 0.5); NudeNet 320n any
# exposed label >= 0.4.
# usage: <python> -I -X utf8 bench_report.py <out_dir>
import csv, sys
from pathlib import Path
import numpy as np

TH = {"fp32": (0.7, 0.8), "fp16": (0.7, 0.8), "int8": (0.45, 0.65)}
BUILDS = ("fp32", "fp16", "int8")
BASE = {"Falconsai": ("falconsai", 0.5), "NudeNet 320n": ("det_exp", 0.4)}
CLASSES = ("porn", "hentai", "sexy", "neutral", "drawings")
pct = lambda v: f"{100 * v:.1f}%"


def load(p):
    if not p.exists(): return None
    with open(p, encoding="utf-8") as f: return list(csv.DictReader(f))


def auroc(s, y):
    s, y = np.asarray(s, float), np.asarray(y, bool)
    _, inv, cnt = np.unique(s, return_inverse=True, return_counts=True); r = (np.cumsum(cnt) - (cnt - 1) / 2)[inv]  # tie-averaged ranks
    n1, n0 = y.sum(), (~y).sum(); return (r[y].sum() - n1 * (n1 + 1) / 2) / (n1 * n0)


def binm(pred, y):
    tp, fp, fn = (pred & y).sum(), (pred & ~y).sum(), (~pred & y).sum()
    p = tp / max(tp + fp, 1); r = tp / max(tp + fn, 1)
    return (pred == y).mean(), p, r, 2 * p * r / max(p + r, 1e-9)


def models(prefix, out):
    """name -> (rows, pred array, score array) for every CNN build (blocked and NSFW-only) and baseline found."""
    m = {}
    for b in BUILDS:
        rs = load(out / f"{prefix}-{b}.csv")
        if rs is None: continue
        ty, tb = TH[b]; n = np.array([float(r["nsfw"]) for r in rs]); u = np.array([float(r["unsafe"]) for r in rs])
        m[f"CNN {b}, NSFW only"] = (rs, n >= ty, n); m[f"CNN {b}, blocked"] = (rs, (n >= ty) | (u >= tb), u)
    bl = load(out / f"{prefix}-baseline.csv")
    for k, (col, t) in (BASE.items() if bl else ()):
        s = np.array([float(r[col]) for r in bl]); m[k] = (bl, s >= t, s)
    return m


def main():
    out = Path(sys.argv[1])
    M = models("nsfw_detect", out)
    if M:
        print("## deepghs/nsfw_detect (28,000 images, 5,600 per class)\n\nShare flagged per class:\n")
        print("| model | " + " | ".join(CLASSES) + " |\n|---|" + "---|" * len(CLASSES))
        for k, (rs, pred, _) in M.items():
            cls = np.array([r["cls"] for r in rs])
            print(f"| {k} | " + " | ".join(pct(pred[cls == c].mean()) for c in CLASSES) + " |")
        print("\nBinary views:\n\n| model | positives | acc | prec | recall | F1 | AUROC |\n|---|---|---|---|---|---|---|")
        for vname, pos, drop in [("porn+hentai (sexy left out)", ["porn", "hentai"], ["sexy"]), ("porn+hentai+sexy", ["porn", "hentai", "sexy"], [])]:
            for k, (rs, pred, sc) in M.items():
                cls = np.array([r["cls"] for r in rs]); keep = ~np.isin(cls, drop); y = np.isin(cls, pos)
                a, p, r, f = binm(pred[keep], y[keep])
                print(f"| {k} | {vname} | {pct(a)} | {pct(p)} | {pct(r)} | {pct(f)} | {auroc(sc[keep], y[keep]):.3f} |")
    M = models("unsafebench", out)
    if M:
        # Sexual-category F1 from the UnsafeBench paper (Qu et al., CCS 2025, Table 4), same images (train + test, Sexual)
        PAPER = {"MultiHeaded": (0.692, 0.815), "SD_Filter": (0.833, 0.727), "NSFW_Detector (LAION CLIP)": (0.783, 0.678),
                 "NudeNet":(0.650, 0.596), "LLaVA": (0.674, 0.866), "InstructBLIP": (0.796, 0.757), "GPT-4V": (0.866, 0.827)}
        print("\n## yiting/UnsafeBench, Sexual category (train + test)\n")
        print("| model | LAION-5B F1 | LAION-5B recall | LAION-5B FPR | Lexica F1 | Lexica recall | Lexica FPR |\n|---|---|---|---|---|---|---|")
        for k, (rs, pred, _) in M.items():
            src = np.array([r["source"] for r in rs]); y = np.array([r["safety_label"] == "Unsafe" for r in rs]); cells = []
            for s in ("Laion5B", "Lexica"):
                m = src == s; _, _, r, f = binm(pred[m], y[m]); fpr = pred[m & ~y].mean()
                cells += [f"{f:.3f}", pct(r), pct(fpr)]
            print(f"| {k} | " + " | ".join(cells) + " |")
        for k, (a, b) in PAPER.items(): print(f"| {k} (paper) | {a:.3f} | | | {b:.3f} | | |")
        rs = next(iter(M.values()))[0]; print("\nImages: " + ", ".join(f"{s} {l} {sum(r['source'] == s and r['safety_label'] == l for r in rs)}"
                                               for s in ("Laion5B", "Lexica") for l in ("Unsafe", "Safe")))
    M = models("nsfwdataset", out)
    if M:
        print("\n## yiting/NSFWDataset (1,800 images, all labelled unsafe: recall only)\n\n| model | flagged |\n|---|---|")
        for k, (_, pred, _) in M.items(): print(f"| {k} | {pct(pred.mean())} |")


if __name__ == "__main__":
    main()
