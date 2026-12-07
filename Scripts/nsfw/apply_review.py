# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Apply the label review saved by make_review.py's page (decisions.json: {path: new group or "drop"}).
# Moves each file inside its own source folder (<base>\<group>\), dropped files to _rejected\<base>\<group>\,
# fixes that folder's manifest.csv, and rewrites the head vectors' meta to match (dropped sources' vectors
# removed), so embed_train.py and train_head.py need no re-run of the embedder. Safe-to-safe moves between
# Open Images ("neg") and safe_people keep the file where it is. Every move is logged to review\moves.csv
# (old, new, decision) for undo. headvec is copied to headvec_pre_review first (once).
# Decisions on held-out files: run again with the eval root as <data_root> (no head vectors there).
# usage: python -I -X utf8 apply_review.py <data_root> <decisions.json> [--dry]
import csv, json, shutil, sys
from pathlib import Path
import numpy as np

SAFE = {"safe_people", "neg", "drawn_safe"}


def main():
    data = Path(sys.argv[1]); dec = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8")); dry = "--dry" in sys.argv
    root = str(data).replace("\\", "/").rstrip("/") + "/"
    moves, newmeta, other, planned = [], {}, 0, set()  # newmeta: old key -> (group, new key) or None (dropped)
    for key, to in sorted(dec.items()):
        if not key.startswith(root): other += 1; continue  # another root (run again with that root)
        rel = key[len(root):]
        if not (data / rel).is_file(): print("skip (not found)", key); continue
        parts = rel.split("/"); base, old = parts[0], ("neg" if parts[0] == "openimages" else parts[1])
        if to == "neg" and base != "openimages": to = "safe_people"  # "neg" exists only as openimages\img
        if to in SAFE and old in SAFE and (base == "openimages" or to == "neg"): continue  # safe to safe: label unchanged
        if to == "drop": dst = f"_rejected/{base}/{old}/{parts[-1]}"
        elif base == "openimages": dst = f"openimages/{to}/{parts[-1]}"
        else: dst = f"{base}/{to}/{parts[-1]}"
        n = 1
        while (data / dst).exists() or dst in planned: dst = dst.rsplit(".", 1)[0] + f"_{n}." + dst.rsplit(".", 1)[1]; n += 1
        planned.add(dst)  # two sources with the same name going to one folder must not overwrite each other
        moves.append((rel, dst, to)); newmeta[key] = None if to == "drop" else (to, root + dst)
    if other: print(other, "decisions under another root skipped")
    print(len(moves), "moves:", {t: sum(m[2] == t for m in moves) for t in sorted({m[2] for m in moves})})
    if dry: [print(" ", m) for m in moves[:20]]; return
    hv = data / "headvec"; bk = data / "headvec_pre_review"
    if hv.is_dir() and not bk.exists(): shutil.copytree(hv, bk)
    log = data / "review" / "moves.csv"; log.parent.mkdir(exist_ok=True); new_log = not log.exists()
    with open(log, "a", newline="", encoding="utf-8") as fh:
        w = csv.writer(fh)
        if new_log: w.writerow(["old", "new", "decision"])
        for rel, dst, to in moves:
            if (data / dst).exists(): sys.exit(f"refusing to overwrite {dst}")  # never replace a file
            (data / dst).parent.mkdir(parents=True, exist_ok=True); shutil.move(data / rel, data / dst); w.writerow([rel, dst, to])
    # manifests: rows keyed by path relative to the base folder
    for base in sorted({m[0].split("/")[0] for m in moves}):
        mf = data / base / "manifest.csv"
        if not mf.is_file(): continue
        rows = list(csv.DictReader(open(mf, encoding="utf-8"))); fields = list(rows[0].keys()) if rows else []
        mv = {m[0][len(base) + 1:]: m for m in moves if m[0].startswith(base + "/")}; keep, gone = [], []
        for r in rows:
            m = mv.get(r["file"])
            if m is None: keep.append(r)
            elif m[2] == "drop": gone.append(r)
            else:
                r["file"] = m[1][len(base) + 1:]
                if "group" in r: r["group"] = m[2]
                keep.append(r)
        for path, rs in ((mf, keep), (data / "_rejected" / f"manifest_{base}.csv", gone)):
            if path != mf and not rs: continue
            app = path != mf and path.exists()
            with open(path, "a" if app else "w", newline="", encoding="utf-8") as fh:
                w = csv.DictWriter(fh, fields)
                if not app: w.writeheader()
                w.writerows(rs)
    # head vectors
    dropped = 0
    for f in sorted(hv.glob("part_*.npz")):
        z = np.load(f); X, meta = z["X"], z["meta"].astype(object); keep = np.ones(len(meta), bool); ch = False  # object: new paths may be longer
        for i, m in enumerate(meta):
            if m[1] in newmeta:
                ch = True; nm = newmeta[m[1]]
                if nm is None: keep[i] = False; dropped += 1
                else: meta[i, 0], meta[i, 1] = nm
        if ch: np.savez(f, X=X[keep], meta=np.array(meta[keep].tolist()))
    print("vectors dropped", dropped, "| log", log, "| backup", bk)


if __name__ == "__main__":
    main()
