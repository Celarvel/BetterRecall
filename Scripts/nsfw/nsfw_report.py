# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Summarise nsfw_eval.py CSVs: block rates per group x variant for today's gate and variants.
# usage: python -I -X utf8 nsfw_report.py base_det.csv [base_cls.csv]
import csv, sys
from collections import defaultdict

rows = {}
for path in sys.argv[1:]:
    for r in csv.DictReader(open(path)):
        k = (r["group"], r["file"], r["variant"])
        d = rows.setdefault(k, {})
        for f in ("cls", "det_exp", "det_cov", "t_exp", "t_cov"):
            if r.get(f) not in (None, "", "nan"):
                d[f] = float(r[f])

RULES = {
    "cls>=0.8": lambda d: d.get("cls", 0) >= 0.8,
    "det>=0.4": lambda d: max(d.get("det_exp", 0), d.get("det_cov", 0)) >= 0.4,
    "det_exp>=0.4": lambda d: d.get("det_exp", 0) >= 0.4,
    "gate_today": lambda d: d.get("cls", 0) >= 0.8 or max(d.get("det_exp", 0), d.get("det_cov", 0)) >= 0.4,
    "det_tiled>=0.4": lambda d: max(d.get("t_exp", 0), d.get("t_cov", 0)) >= 0.4,
    "cls|det_tiled": lambda d: d.get("cls", 0) >= 0.8 or max(d.get("t_exp", 0), d.get("t_cov", 0)) >= 0.4,
}
agg = defaultdict(lambda: defaultdict(int)); n = defaultdict(int)
for (g, f, v), d in rows.items():
    n[(g, v)] += 1
    for name, rule in RULES.items():
        agg[(g, v)][name] += rule(d)
names = list(RULES)
print("| group | variant | n | " + " | ".join(names) + " |")
print("|---|---|---|" + "---|" * len(names))
for (g, v) in sorted(n):
    c = n[(g, v)]
    print(f"| {g} | {v} | {c} | " + " | ".join(f"{100*agg[(g, v)][k]/c:.0f}%" for k in names) + " |")
# pooled
for g in ("explicit", "suggestive", "safe_people", "drawn_explicit", "drawn_safe", "safe_screen"):
    keys = [k for k in n if k[0] == g and k[1] != "alone"]
    tot = sum(n[k] for k in keys)
    if tot:
        print(f"| **{g} screens pooled** | | {tot} | " + " | ".join(f"{100*sum(agg[k][nm] for k in keys)/tot:.0f}%" for nm in names) + " |")
