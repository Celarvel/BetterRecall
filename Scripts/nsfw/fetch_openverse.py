# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Fetch extra training photos through the Openverse API (mostly Flickr), section 7.1 of
# docs\Models\NSFW. Keeps CC0/PDM/CC BY/CC BY-SA photographs only (NC and ND
# skipped), skips Wikimedia results (Commons is fetched by fetch_train_commons.py), drops anything whose
# title or tags hint at minors, naturism or families (same filter as the Commons fetcher), and records
# licence and attribution per file. Anonymous API: 100 requests/min, 1000/day, page_size 20, 240 results
# per query; one request at a time, 1 s apart. Resumable: urls already in manifest.csv are skipped.
# --v11 (CNN filter 1.1): about 4x the queries in several languages and higher targets. With OPENVERSE_CLIENT_ID and
# OPENVERSE_CLIENT_SECRET set (a registered Openverse app), it asks for a bearer token (never printed) and pages deeper
# (page_size 50, 20 pages); without them it stays anonymous.
# --round2 MANIFEST: suggestive photos only, new queries (ROUND2), into a fresh <out_dir>; urls in MANIFEST are skipped.
# usage: python -I -X utf8 fetch_openverse.py <out_dir> [--v11 | --round2 MANIFEST]
import csv, io, json, os, sys, time, urllib.error, urllib.parse, urllib.request
from pathlib import Path
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
from fetch_train_commons import BAD

UA = "BetterRecall-dataset/0.1 (https://github.com/Celarvel/BetterRecall; one request at a time) python-urllib"
API = "https://api.openverse.org/v1/images/"
# group -> (queries, group target)
GROUPS = {
    "explicit": (["nude", "nude woman", "nude man", "naked woman", "naked man", "erotic", "erotic photography",
                  "nude photography", "fine art nude", "artistic nude", "nude model", "naked", "nude portrait",
                  "nude bed", "nude shower", "topless nude", "full frontal", "nude studio", "nude outdoor",
                  "nude male", "nude female", "erotica", "sensual nude", "bodyscape"], 2500),
    "suggestive": (["lingerie", "boudoir", "underwear model", "bikini model", "glamour model", "lingerie model",
                    "corset", "stockings", "sexy", "pinup", "lace lingerie", "topless", "implied nude"], 1200),
}
V11_MORE = {
    "explicit": ["nackt", "aktfotografie", "akt", "desnudo", "desnuda", "nudo artistico", "nu artistique", "naakt", "nudez",
                 "erotik", "nude art photography", "nude black and white", "nude couple", "nude in nature", "nude woman studio",
                 "nude man studio", "nude back", "nude torso", "nude silhouette", "nude window", "nude sofa", "nude chair",
                 "nude mirror", "nude bathtub", "nude water", "nude lake", "nude forest", "nude beach adult", "nude dance",
                 "nude body paint", "nude fashion", "nude film photography", "nude polaroid", "nude self portrait",
                 "self portrait nude", "nude boudoir", "erotic portrait", "erotic art", "sex", "sexual", "penis", "vulva",
                 "breasts", "nipples", "naked body", "naked portrait", "naked man", "naked woman", "art nude", "figure study nude",
                 "life model nude", "nude figure", "nude pose", "nude curves", "nudity", "nude glamour", "nude pinup"],
    "suggestive": ["dessous", "lenceria", "lingerie shoot", "lingerie portrait", "lingerie photography", "boudoir portrait",
                   "boudoir session", "garter belt", "thong", "panties", "bra", "bodysuit", "negligee", "babydoll", "latex",
                   "fetish fashion", "burlesque", "pin-up girl", "pinup model", "glamour shoot", "sexy pose", "seductive",
                   "lace", "fishnet", "nightgown", "underwear man", "men underwear model", "erotic dance", "striptease"],
}
ROUND2 = ["lingerie model studio", "black lingerie", "red lingerie", "white lingerie", "lace bra", "bralette", "corset model", "bustier",
          "stockings and heels", "thigh highs", "suspender belt", "satin robe", "silk robe", "bedroom portrait woman", "boudoir black and white",
          "sensual portrait", "sensual woman", "sexy woman", "sexy man", "sexy model", "sexy dress", "sexy legs", "cleavage", "glamour portrait",
          "glamour photography", "bikini glamour", "swimsuit model", "swimwear model", "bikini photoshoot", "latex model", "leather lingerie",
          "pole dancer", "burlesque dancer", "cabaret dancer", "go-go dancer", "shirtless man underwear", "male underwear", "boxer briefs model",
          "unterwasche model", "ropa interior", "sous-vetements", "intimo donna", "lingerie fashion show", "lingerie runway"]
LIC = {"by": "CC BY", "by-sa": "CC BY-SA", "cc0": "CC0", "pdm": "Public domain"}


def token():
    body = urllib.parse.urlencode(dict(grant_type="client_credentials", client_id=os.environ["OPENVERSE_CLIENT_ID"],
                                       client_secret=os.environ["OPENVERSE_CLIENT_SECRET"])).encode()
    req = urllib.request.Request("https://api.openverse.org/v1/auth_tokens/token/", data=body, headers={"User-Agent": UA})
    return json.load(urllib.request.urlopen(req, timeout=60))["access_token"]


def call(params, auth=None):
    url = API + "?" + urllib.parse.urlencode(params)
    for k in range(5):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA, **({"Authorization": f"Bearer {auth}"} if auth else {})})
            with urllib.request.urlopen(req, timeout=60) as r:
                left = r.headers.get("x-ratelimit-available-anon_sustained")
                return json.load(r), int(left) if left else 999
        except urllib.error.HTTPError as e:
            if e.code == 429:
                time.sleep(min(3600, int(e.headers.get("retry-after") or 120))); continue
            if e.code in (400, 404): return {}, 999  # page past the anonymous depth
            time.sleep(10 * (k + 1))
        except Exception:
            time.sleep(10 * (k + 1))
    return {}, 999


def get(url):
    for k in range(2):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA})
            return urllib.request.urlopen(req, timeout=60).read()
        except urllib.error.HTTPError as e:
            if e.code in (429, 503): time.sleep(min(600, int(e.headers.get("retry-after") or 30))); continue
            return None
        except Exception:
            time.sleep(5 * (k + 1))
    return None


def main():
    out = Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True); v11 = "--v11" in sys.argv
    if v11:
        for g, more in V11_MORE.items(): GROUPS[g] = (GROUPS[g][0] + more, {"explicit": 12000, "suggestive": 5000}[g])
    r2 = sys.argv[sys.argv.index("--round2") + 1] if "--round2" in sys.argv else None
    if r2: GROUPS.clear(); GROUPS["suggestive"] = (ROUND2, 4000)
    auth = token() if (v11 or r2) and os.environ.get("OPENVERSE_CLIENT_ID") else None
    psize, pages = (50, 21) if auth else (20, 13)
    man = out / "manifest.csv"; seen = set(); count = {g: 0 for g in GROUPS}
    if man.exists():
        for r in csv.DictReader(open(man, encoding="utf-8")):
            seen.add(r["url"]); count[r["group"]] = count.get(r["group"], 0) + 1  # older groups (safe_people) too
    if r2: seen |= {r["url"] for r in csv.DictReader(open(r2, encoding="utf-8"))}
    new = not man.exists()
    f = open(man, "a", encoding="utf-8", newline=""); w = csv.writer(f)
    if new: w.writerow(["file", "group", "query", "title", "url", "licence", "artist", "page"])
    n = sum(count.values())
    for g, (queries, target) in GROUPS.items():
        (out / g).mkdir(exist_ok=True)
        for q in queries:
            for page in range(1, pages):
                if count[g] >= target: break
                d, left = call(dict(q=q, mature="true", license="by,by-sa,cc0,pdm", category="photograph",
                                    page_size=psize, page=page), auth)
                time.sleep(1)
                if left < 20: print("daily API quota nearly used; stopping", flush=True); f.close(); return
                res = d.get("results") or []
                if not res: break
                for r in res:
                    if count[g] >= target: break
                    url = r.get("url") or ""
                    if not url or url in seen or r.get("source") == "wikimedia" or r.get("license") not in LIC: continue
                    tags = " ".join(t.get("name", "") for t in r.get("tags") or [])
                    if BAD.search((r.get("title") or "") + " " + tags): continue
                    seen.add(url); data = get(url)
                    if not data: continue
                    try:
                        im = Image.open(io.BytesIO(data)).convert("RGB")
                        if min(im.size) < 256: continue
                        if max(im.size) > 1280: im.thumbnail((1280, 1280), Image.BILINEAR)
                    except Exception:
                        continue
                    name = f"{g}/o{n:05d}.jpg"; im.save(out / name, quality=92); n += 1; count[g] += 1
                    w.writerow([name, g, q, r.get("title") or "", url, LIC[r["license"]], r.get("creator") or "",
                                r.get("foreign_landing_url") or ""])
                f.flush()
            print(g, count[g], q, flush=True)
    f.close(); print("done", count, flush=True)


if __name__ == "__main__":
    main()
