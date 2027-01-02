# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Fetch broad safe negatives for the CNN filter 1.1 from Open Images V7 validation + test (images CC BY 2.0,
# annotations CC BY 4.0): every kind of scene (food, landscapes, objects, animals, rooms, vehicles, text), people
# capped at --people share. Images with a child-like label (Girl, Boy, Child, Baby, Toddler) and images already in
# the earlier Open Images fetch are skipped. Saves at most 1024 px on the long side, writes manifest.csv (licence,
# author, original URL). Resumable. Reuses the metadata files of fetch_openimages.py (--meta DIR).
# usage: python -I -X utf8 fetch_openimages_broad.py <out_dir> --meta <openimages\meta> --skip <manifest.csv,...>
#        [--n 50000] [--people 0.25] [--threads 16] [--seed 23]
# Also fetches the 1.1 hard-negative ordinary scenes (openimages_hard, --people 0.4, skipping both earlier manifests).
import csv, io, random, sys, urllib.request
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from PIL import Image

UA = "BetterRecall-train/0.1"
SKIP = {"Girl", "Boy", "Child", "Baby", "Toddler"}
PEOPLE = {"Person", "Man", "Woman", "Human body", "Human face", "Human head", "Human arm", "Human leg", "Human hand",
          "Human foot", "Human eye", "Human mouth", "Human nose", "Human ear", "Human hair", "Human beard", "Swimwear",
          "Brassiere", "Clothing", "Dress", "Suit", "Footwear"}


def fetch(url):
    return urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": UA}), timeout=60).read()


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    out = Path(a[0]); (out / "img").mkdir(parents=True, exist_ok=True); meta = Path(opt("--meta", ""))
    n, people_share = opt("--n", 50000), opt("--people", 0.25)
    mid = {r[0]: r[1] for r in csv.reader(open(meta / "classes.csv", encoding="utf-8"))}
    labels, split = defaultdict(set), {}
    for sp in ("validation", "test"):
        for r in csv.DictReader(open(meta / f"{sp}-bbox.csv", encoding="utf-8")):
            labels[r["ImageID"]].add(mid.get(r["LabelName"], r["LabelName"])); split[r["ImageID"]] = sp
    info = {}
    for sp in ("validation", "test"):
        for r in csv.DictReader(open(meta / f"{sp}-info.csv", encoding="utf-8")): info[r["ImageID"]] = r
    old = {Path(r["file"]).stem for m in opt("--skip", "").split(",") if m for r in csv.DictReader(open(m, encoding="utf-8"))}
    ok = sorted(i for i, ls in labels.items() if i in info and i not in old and not ls & SKIP)
    ppl = [i for i in ok if labels[i] & PEOPLE]; rest = [i for i in ok if not labels[i] & PEOPLE]
    rng = random.Random(opt("--seed", 23)); rng.shuffle(ppl); rng.shuffle(rest)
    k = min(len(ppl), int(n * people_share)); pick = ppl[:k] + rest[:n - k]; rng.shuffle(pick)
    print(f"eligible {len(ok)} (people {len(ppl)}, other {len(rest)}); picking {len(pick)} (people {k})", flush=True)
    man = out / "manifest.csv"
    done = {r["file"] for r in csv.DictReader(open(man, encoding="utf-8"))} if man.exists() else set()
    f = open(man, "a", newline="", encoding="utf-8")
    w = csv.DictWriter(f, fieldnames=["file", "labels", "split", "licence", "author", "original"])
    if not done: w.writeheader()
    todo = [i for i in pick if f"img/{i}.jpg" not in done]

    def get(i):
        try:
            im = Image.open(io.BytesIO(fetch(f"https://open-images-dataset.s3.amazonaws.com/{split[i]}/{i}.jpg"))).convert("RGB")
            im.thumbnail((1024, 1024)); im.save(out / f"img/{i}.jpg", quality=90); return i, None
        except Exception as e: return i, e

    got, bad = len(done), 0
    with ThreadPoolExecutor(opt("--threads", 16)) as ex:
        for i, e in ex.map(get, todo):
            if e: bad += 1; continue
            r = info[i]
            w.writerow(dict(file=f"img/{i}.jpg", labels="|".join(sorted(labels[i]))[:300], split=split[i], licence=r.get("License", ""),
                            author=r.get("Author", ""), original=r.get("OriginalURL", ""))); got += 1
            if got % 1000 == 0: f.flush(); print("saved", got, "failed", bad, flush=True)
    f.close(); print("done", got, "failed", bad)


if __name__ == "__main__":
    main()
