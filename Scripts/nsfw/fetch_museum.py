# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# CNN filter 1.1: public-domain nude photographs from museum open-access collections (docs\Models\NSFW):
# The Met (Open Access API v1.1 search, Photographs department, isPublicDomain); the Art Institute of Chicago
# (dropped: its API now serves scripts a Cloudflare challenge). Titles go through the minors/naturism/family filter (BAD) and the
# sculpture filter (SCULPT: photographs of statues are safe in 1.1). Group "explicit" is a weak label: the teacher
# pass and review decide. Saves <out>\explicit\m<met|aic><id>.jpg at most 1280 px, manifest.csv with title, artist,
# credit and page. Resumable.
# usage: python -I -X utf8 fetch_museum.py <out_dir>
import csv, io, json, sys, time, urllib.parse, urllib.request
from pathlib import Path
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))
from fetch_train_commons import BAD, SCULPT

UA = "BetterRecall-dataset/0.1 (https://github.com/Celarvel/BetterRecall; one request at a time) python-urllib"
QUERIES = ["nude", "naked", "nu", "nue", "nudes", "akt", "nackt", "academie", "academy figure", "figure study", "female nude",
           "male nude", "reclining nude", "seated nude", "standing nude", "bather", "bathers", "erotic", "boudoir", "torso",
           "odalisque", "artist's model", "model posing", "nude study", "draped figure", "undressed"]


def get(url, tries=4):
    for k in range(tries):
        try:
            return urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": UA}), timeout=90).read()
        except Exception:
            time.sleep(5 * (k + 1))
    return None


def getj(url):
    b = get(url); return json.loads(b) if b else {}


def met():
    ids = set()
    for q in QUERIES:  # v1/search was retired 2026-10-01; v1.1 pages with offset/limit
        off = 0
        while True:
            j = getj("https://collectionapi.metmuseum.org/public/collection/v1.1/search?" +
                     urllib.parse.urlencode(dict(departmentId=19, hasImages="true", q=q, offset=off, limit=100)))
            got = j.get("objectIDs") or []; ids |= set(got); time.sleep(0.3); off += len(got)
            if not got or off >= (j.get("total") or 0): break
    print("met candidates", len(ids), flush=True)
    for i in sorted(ids):
        o = getj(f"https://collectionapi.metmuseum.org/public/collection/v1/objects/{i}"); time.sleep(0.2)
        if not o.get("isPublicDomain") or not o.get("primaryImage"): continue
        yield dict(id=f"met{i}", url=o["primaryImage"], title=o.get("title", ""), artist=o.get("artistDisplayName", ""),
                   credit=o.get("creditLine", ""), page=o.get("objectURL", ""), licence="CC0 (The Met Open Access)")


def aic():
    seen = set()
    for q in QUERIES:
        for page in range(1, 11):
            j = getj("https://api.artic.edu/api/v1/artworks/search?" + urllib.parse.urlencode({
                "q": q, "query[term][is_public_domain]": "true", "limit": 100, "page": page,
                "fields": "id,title,image_id,artwork_type_title,artist_display,credit_line,is_public_domain"}))
            data = j.get("data") or []; time.sleep(0.5)
            for o in data:
                if o["id"] in seen or o.get("artwork_type_title") != "Photograph" or not o.get("image_id"): continue
                seen.add(o["id"])
                yield dict(id=f"aic{o['id']}", url=f"https://www.artic.edu/iiif/2/{o['image_id']}/full/843,/0/default.jpg",
                           title=o.get("title", ""), artist=(o.get("artist_display") or "")[:120], credit=o.get("credit_line", ""),
                           page=f"https://www.artic.edu/artworks/{o['id']}", licence="CC0 (Art Institute of Chicago)")
            if len(data) < 100: break


def main():
    out = Path(sys.argv[1]); (out / "explicit").mkdir(parents=True, exist_ok=True)
    man = out / "manifest.csv"; fields = ["file", "group", "id", "title", "artist", "credit", "licence", "url", "page"]
    rows = list(csv.DictReader(open(man, encoding="utf-8"))) if man.exists() else []
    done = {r["id"] for r in rows}
    f = open(man, "a", newline="", encoding="utf-8"); w = csv.DictWriter(f, fieldnames=fields)
    if not rows: w.writeheader()
    got = len(rows)
    for src in (met,):  # aic(): api.artic.edu now answers scripts with a Cloudflare challenge, so it is not used
        for m in src():
            if m["id"] in done or BAD.search(m["title"]) or SCULPT.search(m["title"]): continue
            done.add(m["id"]); data = get(m["url"])
            try:
                im = Image.open(io.BytesIO(data)).convert("RGB")
                if min(im.size) < 256: continue
                im.thumbnail((1280, 1280))
            except Exception: continue
            name = f"explicit/m{m['id']}.jpg"; im.save(out / name, quality=92)
            w.writerow(dict(file=name, group="explicit", **m)); f.flush(); got += 1
            if got % 50 == 0: print("saved", got, flush=True)
            time.sleep(0.5)
    print("done", got)


if __name__ == "__main__":
    main()
