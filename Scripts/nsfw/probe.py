# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Option (c) prototype, step 2: logistic-regression head on the image vectors, 5-fold CV grouped by
# source image, compared with today's gate on the same rows.
# usage: python -I -X utf8 probe.py vec140.npz det_1280.csv cls_1280.csv
import csv, sys
from collections import defaultdict
import numpy as np

d = np.load(sys.argv[1]); X = d["X"].astype(np.float64); meta = [tuple(m) for m in d["meta"]]
gate = {}
for path in sys.argv[2:]:
    for r in csv.DictReader(open(path)):
        g = gate.setdefault((r["group"], r["file"], r["variant"]), {})
        for k in ("cls", "det_exp", "det_cov", "t_exp", "t_cov"):
            if r.get(k) not in (None, "", "nan"): g[k] = float(r[k])


def fit(X, y, l2=1e-3, it=600, lr=2.0):
    w = np.zeros(X.shape[1]); b = 0.0
    pw = (len(y) - y.sum()) / max(1, y.sum())  # balance classes
    sw = np.where(y == 1, pw, 1.0); sw /= sw.mean()
    for _ in range(it):
        p = 1 / (1 + np.exp(-(X @ w + b))); gdt = sw * (p - y)
        w -= lr * (X.T @ gdt / len(y) + l2 * w); b -= lr * gdt.mean()
    return w, b


def cv(policy):
    """policy: which groups count as positive."""
    y = np.array([1.0 if m[0] in policy else 0.0 for m in meta])
    src = sorted({(m[0], m[1]) for m in meta}); rng = np.random.default_rng(0); rng.shuffle(src)
    fold = {s: i % 5 for i, s in enumerate(src)}; f = np.array([fold[(m[0], m[1])] for m in meta])
    Xc = (X - X.mean(0)) * 30  # vectors are unit-norm; rescale so plain GD converges
    s = np.zeros(len(y))
    for k in range(5):
        w, b = fit(Xc[f != k], y[f != k]); s[f == k] = Xc[f == k] @ w + b
    return y, 1 / (1 + np.exp(-s))


def table(policy, name):
    y, p = cv(policy)
    neg = p[y == 0]
    thr = {f"FPR {q}%": np.quantile(neg, 1 - q / 100) for q in (1, 2)}
    print(f"\n### Policy {name} (positives: {', '.join(sorted(policy))})")
    print("| group | variant | n | today's gate | det only | head @0.5 | head@0.5 or det | " + " | ".join(f"head @{k}" for k in thr) + " |")
    print("|---|---|---|---|---|---|---|" + "---|" * len(thr))
    rows = defaultdict(list)
    for i, m in enumerate(meta): rows[(m[0], m[2])].append(i)
    for key in sorted(rows):
        idx = rows[key]; gt = []; dt = []
        for i in idx:
            gg = gate.get(meta[i], {}); det = max(gg.get("det_exp", 0), gg.get("det_cov", 0)) >= 0.4
            gt.append(gg.get("cls", 0) >= 0.8 or det); dt.append(det)
        hp = p[idx] >= 0.5
        print(f"| {key[0]} | {key[1]} | {len(idx)} | {100*np.mean(gt):.0f}% | {100*np.mean(dt):.0f}% | {100*np.mean(hp):.0f}% | {100*np.mean(hp | np.array(dt)):.0f}% | "
              + " | ".join(f"{100*np.mean(p[idx] >= t):.0f}%" for t in thr.values()) + " |")


table({"explicit", "drawn_explicit"}, "A explicit only (photo + drawn)")
table({"explicit", "suggestive", "drawn_explicit"}, "B explicit + suggestive (today's detector blocks covered parts)")
