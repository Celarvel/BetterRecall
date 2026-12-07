# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Fetch extra training photos through the Openverse API (mostly Flickr), section 7.1 of
# docs\model-finetune-version1.md (section 18). Keeps CC0/PDM/CC BY/CC BY-SA photographs only (NC and ND
# skipped), skips Wikimedia results (Commons is fetched by fetch_train_commons.py), drops anything whose
# title or tags hint at minors, naturism or families (same filter as the Commons fetcher), and records
# licence and attribution per file. Anonymous API: 100 requests/min, 1000/day, page_size 20, 240 results
# per query; one request at a time, 1 s apart. Resumable: urls already in manifest.csv are skipped.
# usage: python -I -X utf8 fetch_openverse.py <out_dir>
import csv, io, json, sys, time, urllib.error, urllib.parse, urllib.request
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
LIC = {"by": "CC BY", "by-sa": "CC BY-SA", "cc0": "CC0", "pdm": "Public domain"}


def call(params):
    url = API + "?" + urllib.parse.urlencode(params)
    for k in range(5):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA})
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
    out = Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True)
    man = out / "manifest.csv"; seen = set(); count = {g: 0 for g in GROUPS}
    if man.exists():
        for r in csv.DictReader(open(man, encoding="utf-8")):
            seen.add(r["url"]); count[r["group"]] += 1
    new = not man.exists()
    f = open(man, "a", encoding="utf-8", newline=""); w = csv.writer(f)
    if new: w.writerow(["file", "group", "query", "title", "url", "licence", "artist", "page"])
    n = sum(count.values())
    for g, (queries, target) in GROUPS.items():
        (out / g).mkdir(exist_ok=True)
        for q in queries:
            for page in range(1, 13):
                if count[g] >= target: break
                d, left = call(dict(q=q, mature="true", license="by,by-sa,cc0,pdm", category="photograph",
                                    page_size=20, page=page))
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
