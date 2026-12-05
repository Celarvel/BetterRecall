# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# D4 (2026-12-05): the user's curated set is used for training, with a frozen held-out part for eval.
# Splits commons\{explicit,suggestive,safe_people} 80/20 per group, keeping near-duplicates (dHash
# Hamming <= 8) on the same side, moves the training part to <data_root>\train\<group>\ and writes
# split.csv (old path, new path, split, dup group) in the eval root so the move can be undone.
# --src DIR splits a new drop folder instead (DIR\<group>\): the held-out part moves to
# <eval_root>\commons\<group>, the rest to <data_root>\train\<group>. split.csv is appended to.
# usage: python -I -X utf8 split_set.py <eval_root> <data_root> [--src DIR] [--dry]
import csv, random, shutil, sys
from pathlib import Path
from PIL import Image

EXT = (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif")
HOLD = 0.2


def dhash(p, n=8):
    a = list(Image.open(p).convert("L").resize((n + 1, n), Image.BILINEAR).getdata())
    return sum(1 << i for i, (x, y) in enumerate((a[r * (n + 1) + c], a[r * (n + 1) + c + 1]) for r in range(n) for c in range(n)) if x > y)


def main():
    root, data = Path(sys.argv[1]), Path(sys.argv[2]); dry = "--dry" in sys.argv
    src = Path(sys.argv[sys.argv.index("--src") + 1]) if "--src" in sys.argv else root / "commons"
    files = [(g, p) for g in ("explicit", "suggestive", "safe_people", "drawn_explicit", "drawn_safe") if (src / g).is_dir()
             for p in sorted((src / g).iterdir()) if p.suffix.lower() in EXT]
    hashes = {}
    for g, p in files:
        try: hashes[p] = dhash(p)
        except Exception as e: print("skip", p, e)
    # union-find over near-duplicates, across groups too
    par = {p: p for p in hashes}
    def find(x):
        while par[x] != x: par[x] = par[par[x]]; x = par[x]
        return x
    ps = list(hashes)
    for i, a in enumerate(ps):
        for b in ps[i + 1:]:
            if bin(hashes[a] ^ hashes[b]).count("1") <= 8: par[find(a)] = find(b)
    clusters = {}
    for p in ps: clusters.setdefault(find(p), []).append(p)
    rng = random.Random(1205); rows = []
    for g in ("explicit", "suggestive", "safe_people", "drawn_explicit", "drawn_safe"):
        cl = sorted({find(p) for gg, p in files if gg == g and p in hashes}, key=str); rng.shuffle(cl)
        n = sum(1 for gg, p in files if gg == g and p in hashes); held = 0
        for c in cl:
            members = [p for p in clusters[c] if p.parent.name == g]
            side = "eval" if held < HOLD * n else "train"
            if side == "eval": held += len(members)
            for p in members:
                new = (p if src == root / "commons" else root / "commons" / g / p.name) if side == "eval" else data / "train" / g / p.name
                rows.append((str(p), str(new), side, g, str(c.name)))
        print(g, "n", n, "eval", held, "train", n - held)
    print("dup clusters with >1 file:", sum(1 for v in clusters.values() if len(v) > 1))
    if dry: return
    new_file = not (root / "split.csv").exists()
    with open(root / "split.csv", "a", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        if new_file: w.writerow(["old", "new", "split", "group", "dup_group"])
        w.writerows(rows)
    for old, new, side, g, _ in rows:
        if old != new:
            Path(new).parent.mkdir(parents=True, exist_ok=True); shutil.move(old, new)
    print("moved", sum(r[0] != r[1] for r in rows))


if __name__ == "__main__":
    main()
