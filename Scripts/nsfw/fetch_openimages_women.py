# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# CNN filter 1.1 data round 2: ordinary photos of women, dresses, legs, skirts, heels and swimwear from the Open Images V7
# TRAIN split (images CC BY 2.0, annotations CC BY 4.0), the kinds of safe photo the filter still blocked most.
# Images with a child-like label (Girl, Boy, Child, Baby, Toddler) are skipped; "Brassiere" images go to <out>\bra (suggestive
# candidates, not safe). At most 1024 px, manifest.csv with licence, author and original URL. Resumable.
# usage: python -I -X utf8 fetch_openimages_women.py <out_dir> --meta <dir with classes.csv, train-bbox.csv, train-info.csv>
#        [--n 40000] [--threads 24] [--seed 31]
import csv, io, random, sys, urllib.request
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from PIL import Image

UA = "dataset-fetch/0.1"
SKIP = {"Girl", "Boy", "Child", "Baby", "Toddler"}
QUOTA = [("rare", {"Swimwear", "Miniskirt", "High heels", "Skirt", "Shorts"}, 0.2), ("leg", {"Human leg"}, 0.25), ("dress", {"Dress"}, 0.15), ("woman", {"Woman"}, 1.0)]


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    out, meta, n = Path(a[0]), Path(opt("--meta", "")), opt("--n", 40000)
    for d in ("img", "bra"): (out / d).mkdir(parents=True, exist_ok=True)
    mid = {r[0]: r[1] for r in csv.reader(open(meta / "classes.csv", encoding="utf-8"))}
    want = set().union(*(s for _, s, _ in QUOTA)) | {"Brassiere"}; keep = {m: c for m, c in mid.items() if c in want | SKIP}
    labels = defaultdict(set)
    with open(meta / "train-bbox.csv", encoding="utf-8") as f:
        next(f)
        for l in f:
            i, _, m, _ = l.split(",", 3)
            if m in keep: labels[i].add(keep[m])
    ok = sorted(i for i, ls in labels.items() if ls & want and not ls & SKIP); rng = random.Random(opt("--seed", 31)); rng.shuffle(ok)
    pick = {i: "bra" for i in [i for i in ok if "Brassiere" in labels[i]][:3000]}; left = n; log = {}
    for name, s, share in QUOTA:
        c = [i for i in ok if i not in pick and labels[i] & s][:min(left, int(n * share))]; left -= len(c); log[name] = len(c); pick.update((i, "img") for i in c)
    print("eligible", len(ok), "picked", log, "brassiere", sum(v == "bra" for v in pick.values()), flush=True)
    info = {}
    with open(meta / "train-info.csv", encoding="utf-8") as f:
        for r in csv.DictReader(f):
            if r["ImageID"] in pick: info[r["ImageID"]] = r
    man = out / "manifest.csv"; done = {r["file"] for r in csv.DictReader(open(man, encoding="utf-8"))} if man.exists() else set()
    f = open(man, "a", newline="", encoding="utf-8"); w = csv.DictWriter(f, ["file", "labels", "split", "licence", "author", "original"])
    if not done: w.writeheader()
    todo = [i for i in pick if i in info and f"{pick[i]}/{i}.jpg" not in done]; rng.shuffle(todo)

    def get(i):
        for k in range(2):
            try:
                req = urllib.request.Request(f"https://open-images-dataset.s3.amazonaws.com/train/{i}.jpg", headers={"User-Agent": UA})
                im = Image.open(io.BytesIO(urllib.request.urlopen(req, timeout=60).read())).convert("RGB")
                im.thumbnail((1024, 1024)); im.save(out / pick[i] / f"{i}.jpg", quality=90); return i, None
            except Exception as e: err = e
        return i, err

    got, bad = len(done), 0
    with ThreadPoolExecutor(opt("--threads", 24)) as ex:
        for i, e in ex.map(get, todo):
            if e: bad += 1; continue
            r = info[i]; got += 1
            w.writerow(dict(file=f"{pick[i]}/{i}.jpg", labels="|".join(sorted(labels[i])), split="train", licence=r.get("License", ""), author=r.get("Author", ""), original=r.get("OriginalURL", "")))
            if got % 1000 == 0: f.flush(); print("saved", got, "failed", bad, flush=True)
    f.close(); print("done", got, "failed", bad)


if __name__ == "__main__":
    main()
