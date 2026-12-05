# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Fetch Open Images V7 negatives (people, swimwear, underwear, sport, beach; annotations CC BY 4.0,
# images CC BY 2.0) from the validation and test splits for the NSFW detector (plan section 7.1).
# Images with a child-like label (Girl, Boy, Child, Baby, Toddler) are skipped. Saves images at most
# 1280 px wide and writes manifest.csv with licence, author and original URL. Resumable.
# usage: python -I -X utf8 fetch_openimages.py <out_dir> [--n 3000]
import csv, io, random, sys, time, urllib.request
from collections import defaultdict
from pathlib import Path
from PIL import Image

UA = "BetterRecall-train/0.1"
GS = "https://storage.googleapis.com/openimages"
META = {
    "classes.csv": f"{GS}/v7/oidv7-class-descriptions-boxable.csv",
    "validation-bbox.csv": f"{GS}/v5/validation-annotations-bbox.csv",
    "test-bbox.csv": f"{GS}/v5/test-annotations-bbox.csv",
    "validation-info.csv": f"{GS}/2018_04/validation/validation-images-with-rotation.csv",
    "test-info.csv": f"{GS}/2018_04/test/test-images-with-rotation.csv",
}
# class name -> share of the target
WANT = {"Swimwear": 0.25, "Brassiere": 0.10, "Woman": 0.25, "Man": 0.15, "Human body": 0.10, "Person": 0.15}
SKIP = {"Girl", "Boy", "Child", "Baby", "Toddler"}


def fetch(url):
    req = urllib.request.Request(url, headers={"User-Agent": UA})
    return urllib.request.urlopen(req, timeout=120).read()


def main():
    out = Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True); (out / "img").mkdir(exist_ok=True)
    n = int(sys.argv[sys.argv.index("--n") + 1]) if "--n" in sys.argv else 3000
    meta = out / "meta"; meta.mkdir(exist_ok=True)
    for name, url in META.items():
        if not (meta / name).exists():
            print("get", name, flush=True); (meta / name).write_bytes(fetch(url))
    mid = {r[1]: r[0] for r in csv.reader(open(meta / "classes.csv", encoding="utf-8"))}
    want = {mid[k]: k for k in WANT}; skip = {mid[k] for k in SKIP if k in mid}
    labels = defaultdict(set); split = {}
    for sp in ("validation", "test"):
        for r in csv.DictReader(open(meta / f"{sp}-bbox.csv", encoding="utf-8")):
            labels[r["ImageID"]].add(r["LabelName"]); split[r["ImageID"]] = sp
    info = {}
    for sp in ("validation", "test"):
        for r in csv.DictReader(open(meta / f"{sp}-info.csv", encoding="utf-8")):
            info[r["ImageID"]] = r
    by = defaultdict(list)
    for i, ls in labels.items():
        if ls & skip or i not in info: continue
        for m in ls:
            if m in want: by[want[m]].append(i)
    rng = random.Random(11); pick = []; chosen = set()
    for cls, share in WANT.items():
        ids = sorted(by[cls]); rng.shuffle(ids); k = 0
        for i in ids:
            if k >= int(n * share): break
            if i in chosen: continue
            chosen.add(i); pick.append((i, cls)); k += 1
        print(cls, "available", len(by[cls]), "picked", k, flush=True)
    man = out / "manifest.csv"; done = set()
    if man.exists(): done = {r["file"] for r in csv.DictReader(open(man, encoding="utf-8"))}
    f = open(man, "a", newline="", encoding="utf-8")
    w = csv.DictWriter(f, fieldnames=["file", "class", "split", "licence", "author", "original"])
    if not done: w.writeheader()
    got = len(done)
    for i, cls in pick:
        name = f"img/{i}.jpg"
        if name in done: continue
        try:
            im = Image.open(io.BytesIO(fetch(f"https://open-images-dataset.s3.amazonaws.com/{split[i]}/{i}.jpg"))).convert("RGB")
        except Exception as e:
            print("fail", i, e); continue
        im.thumbnail((1280, 1280)); im.save(out / name, quality=92)
        r = info[i]
        w.writerow(dict(file=name, **{"class": cls}, split=split[i], licence=r.get("License", ""),
                        author=r.get("Author", ""), original=r.get("OriginalURL", ""))); f.flush()
        got += 1
        if got % 200 == 0: print("saved", got, flush=True)
    print("done", got)


if __name__ == "__main__":
    main()
