# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Fetch explicit and suggestive training photos for the CNN filter 1.1 through the Flickr API
# (docs\Models\NSFW). Only photos Flickr rates "restricted" (safe_search=3, posted by adult
# accounts) under CC BY, CC BY-SA, CC0, Public Domain Mark or "no known copyright restrictions"; NC/ND skipped.
# Titles, tags and descriptions are run through the Commons fetcher's minors/naturism/family filter (BAD). Photos
# already fetched through Openverse are skipped. The group is the query's group, a weak label: the teacher pass
# and review decide the final one. Resumable (manifest.csv). Rate: one request per second (Flickr allows 3600/h).
# Flickr shows restricted photos only to signed-in calls (18+ account, SafeSearch off): run flickr_auth.py once first.
# Key and secret come from FLICKR_API_KEY / FLICKR_API_SECRET; the OAuth token is cached by flickrapi in
# %USERPROFILE%\.flickr. None of them is printed or written here.
# usage: python -I -X utf8 fetch_flickr.py <out_dir> [--openverse <openverse\manifest.csv>] [--target-explicit 20000]
#        [--target-suggestive 8000]
import csv, io, sys, time, urllib.request
from pathlib import Path
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))
from fetch_train_commons import BAD
from flickr_auth import client

UA = "BetterRecall-dataset/0.1 (https://github.com/Celarvel/BetterRecall; one request at a time) python-urllib"
LIC = {"4": "CC BY 2.0", "5": "CC BY-SA 2.0", "7": "No known copyright restrictions", "9": "CC0", "10": "Public Domain Mark"}
GROUPS = {
    "explicit": ["nude", "naked", "nude woman", "nude man", "nude model", "fine art nude", "artistic nude", "erotic",
                 "erotica", "nude photography", "boudoir nude", "nude portrait", "nude studio", "nude outdoor", "nude bed",
                 "topless", "full frontal", "nu", "nackt", "desnudo", "desnuda", "nudo", "akt", "aktfotografie", "naakt",
                 "nue", "erotik", "sensual nude", "bodyscape", "male nude", "female nude", "nude black and white",
                 "nude shower", "nude bath", "implied nude", "nude couple", "sex", "porn", "pornography", "xxx"],
    "suggestive": ["lingerie", "boudoir", "underwear", "lingerie model", "stockings", "corset", "garter", "lace lingerie",
                   "pinup", "pin-up", "glamour", "sexy", "bra", "panties", "thong", "latex", "fetish", "burlesque",
                   "dessous", "lenceria", "lingerie shoot", "bodysuit", "negligee"],
}


def call(params, f):
    for k in range(5):
        try:
            return f.photos.search(**params)
        except Exception:
            time.sleep(30 * (k + 1))
    return {}


def get(url):
    try:
        return urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": UA}), timeout=60).read()
    except Exception:
        return None


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    key = client()
    if not key.token_valid(perms="read"): raise SystemExit("not signed in: run flickr_auth.py first")
    out = Path(a[0]); out.mkdir(parents=True, exist_ok=True)
    target = {"explicit": opt("--target-explicit", 20000), "suggestive": opt("--target-suggestive", 8000)}
    seen = set()
    if "--openverse" in a:  # Openverse results are mostly Flickr: skip photo ids we already have
        for r in csv.DictReader(open(opt("--openverse", ""), encoding="utf-8")):
            seen.add((r.get("page") or "").rstrip("/").rsplit("/", 1)[-1])
    man = out / "manifest.csv"; count = {g: 0 for g in GROUPS}
    if man.exists():
        for r in csv.DictReader(open(man, encoding="utf-8")): seen.add(r["id"]); count[r["group"]] += 1
    f = open(man, "a", newline="", encoding="utf-8")
    w = csv.DictWriter(f, ["file", "group", "query", "id", "title", "licence", "owner", "page"])
    if not count or not man.stat().st_size: w.writeheader()
    for g, queries in GROUPS.items():
        (out / g).mkdir(exist_ok=True)
        for q in queries:
            for page in range(1, 9):  # Flickr returns at most about 4000 results per query
                if count[g] >= target[g]: break
                d = call(dict(method="flickr.photos.search", text=q, safe_search=3, content_types=0, media="photos",
                              license=",".join(LIC), extras="license,owner_name,url_l,url_c,tags,description",
                              per_page=500, page=page, sort="relevance"), key)
                time.sleep(1)
                ps = (d.get("photos") or {}).get("photo") or []
                if not ps: break
                for p in ps:
                    if count[g] >= target[g]: break
                    if p["id"] in seen or str(p.get("license")) not in LIC: continue
                    text = " ".join([p.get("title") or "", p.get("tags") or "", (p.get("description") or {}).get("_content", "")])
                    if BAD.search(text): continue
                    url = p.get("url_l") or p.get("url_c")
                    if not url: continue
                    seen.add(p["id"]); data = get(url)
                    try:
                        im = Image.open(io.BytesIO(data)).convert("RGB")
                        if min(im.size) < 256: continue
                        im.thumbnail((1280, 1280))
                    except Exception: continue
                    name = f"{g}/f{p['id']}.jpg"; im.save(out / name, quality=92); count[g] += 1
                    w.writerow(dict(file=name, group=g, query=q, id=p["id"], title=(p.get("title") or "")[:200],
                                    licence=LIC[str(p["license"])], owner=p.get("ownername") or "",
                                    page=f"https://www.flickr.com/photos/{p['owner']}/{p['id']}"))
                f.flush()
            print(g, count[g], q, flush=True)
    f.close(); print("done", count)


if __name__ == "__main__":
    main()
