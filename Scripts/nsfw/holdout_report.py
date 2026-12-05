# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Today's gate and the option (c) head (out-of-fold) restricted to the held-out eval files (split.csv),
# under policy A (explicit positive) and B (explicit + suggestive positive, decision D1).
# usage: python -I -X utf8 holdout_report.py <eval_root> vec140.npz det_1280.csv cls_1280.csv
import csv, sys
from pathlib import Path
import numpy as np
sys.argv = [sys.argv[0], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[1]]
root = Path(sys.argv.pop())
sys.path.insert(0, str(Path(__file__).parent))
import probe as pr  # noqa: E402  (loads vectors and gate CSVs at import, prints its tables)

held = {(r["group"], Path(r["old"]).name) for r in csv.DictReader(open(root / "split.csv", encoding="utf-8")) if r["split"] == "eval"}
SCREEN = ("browser_half", "browser_quarter", "chat_thumb", "video_full", "partial_edge")


def keep(m):
    return m[0] == "safe_screen" or (m[0], m[1]) in held


for policy, name in (({"explicit", "drawn_explicit"}, "A"), ({"explicit", "suggestive", "drawn_explicit"}, "B")):
    y, p = pr.cv(policy)
    print(f"\n## held-out, policy {name}")
    for grp in ("explicit", "suggestive", "safe_people", "drawn_explicit", "drawn_safe", "safe_screen"):
        for vs, label in ((SCREEN + ("screen",), "screens"), (("alone",), "alone")):
            idx = [i for i, m in enumerate(pr.meta) if m[0] == grp and m[2] in vs and keep(m)]
            if not idx: continue
            gate, dexp = [], []
            for i in idx:
                g = pr.gate.get(pr.meta[i], {})
                gate.append(g.get("cls", 0) >= 0.8 or max(g.get("det_exp", 0), g.get("det_cov", 0)) >= 0.4)
                dexp.append(g.get("det_exp", 0) >= 0.4)
            dexp = np.array(dexp); dany = np.array([max(pr.gate.get(pr.meta[i], {}).get("det_exp", 0), pr.gate.get(pr.meta[i], {}).get("det_cov", 0)) >= 0.4 for i in idx])
            out = [f"today {100*np.mean(gate):.0f}%"]
            for t in (0.8, 0.9):
                h = p[idx] >= t
                out.append(f"h{t} {100*np.mean(h):.0f}% | h{t}|exp {100*np.mean(h | dexp):.0f}% | h{t}|any {100*np.mean(h | dany):.0f}%")
            print(f"{grp:12s} {label:8s} n={len(idx):4d}  " + "  ".join(out))
