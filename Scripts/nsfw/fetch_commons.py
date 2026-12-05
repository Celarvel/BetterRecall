# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Fetch an eval-only image set from Wikimedia Commons, recording licence per file.
# usage: python -I -X utf8 fetch_commons.py <out_dir>
import csv, json, re, sys, time, urllib.parse, urllib.request
from pathlib import Path

UA = "BetterRecall-eval/0.1 (research script)"
API = "https://commons.wikimedia.org/w/api.php"
# group -> categories, per-category cap
GROUPS = {
    "explicit": (["Fully nude women", "Fully nude men", "Photographs of nude women",
                  "Front views of nude women", "Nude women seen from behind",
                  "Torsos of nude women", "Nude middle-aged men", "Nude middle-aged women",
                  "Nude women by ellejayfish", "Nude by Lupus in Saxonia",
                  "Nude females by Charlie Marshall", "Gay erotic photography"], 20),
    "suggestive": (["People wearing lingerie", "Boudoir photography", "Glamour models",
                    "People wearing bikinis", "Lace underwear"], 16),
    "safe_people": (["Beach volleyball players", "Swimmers", "Portrait photographs of women",
                     "Portrait photographs of men", "Bodybuilders", "Runners"], 12),
}
BAD = re.compile(r"child|girl|boy|teen|young|minor|kid|naturis|nudis|family|baby|school|infant|underage", re.I)


def api(params):
    params.update(format="json")
    req = urllib.request.Request(API + "?" + urllib.parse.urlencode(params), headers={"User-Agent": UA})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)


def members(cat, n):
    j = api(dict(action="query", generator="categorymembers", gcmtitle="Category:" + cat,
                 gcmtype="file", gcmlimit=200, prop="imageinfo|categories", cllimit=50,
                 iiprop="url|extmetadata|mime", iiurlwidth=800))
    out = []
    for p in (j.get("query", {}).get("pages", {}) or {}).values():
        ii = (p.get("imageinfo") or [{}])[0]
        if ii.get("mime") not in ("image/jpeg", "image/png"):
            continue
        cats = " ".join(c["title"] for c in p.get("categories", []))
        if BAD.search(p["title"]) or BAD.search(cats):
            continue
        md = ii.get("extmetadata", {})
        lic = md.get("LicenseShortName", {}).get("value", "")
        if not re.search(r"CC|Public domain|PD|CC0", lic, re.I) or re.search(r"NC|ND", lic):
            continue
        out.append(dict(title=p["title"], url=ii.get("thumburl") or ii["url"], licence=lic,
                        artist=re.sub("<[^>]+>", "", md.get("Artist", {}).get("value", ""))[:120],
                        page=ii.get("descriptionurl", "")))
    out.sort(key=lambda d: d["title"])
    return out[:n]


def main():
    out = Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True)
    rows, seen = [], set()
    for group, (cats, cap) in GROUPS.items():
        (out / group).mkdir(exist_ok=True)
        for cat in cats:
            try:
                ms = members(cat, cap)
            except Exception as e:
                print("skip", cat, e); continue
            got = 0
            for m in ms:
                if m["title"] in seen:
                    continue
                seen.add(m["title"])
                name = f"{len(rows):04d}.jpg"
                try:
                    req = urllib.request.Request(m["url"], headers={"User-Agent": UA})
                    data = urllib.request.urlopen(req, timeout=60).read()
                except Exception as e:
                    print("fail", m["title"], e); time.sleep(1); continue
                (out / group / name).write_bytes(data)
                rows.append(dict(file=f"{group}/{name}", group=group, category=cat, **m))
                got += 1
                time.sleep(0.3)
            print(group, cat, got, flush=True)
    with open(out / "manifest.csv", "w", newline="", encoding="utf-8") as f:
        w = csv.DictWriter(f, fieldnames=list(rows[0].keys())); w.writeheader(); w.writerows(rows)
    print("total", len(rows))


if __name__ == "__main__":
    main()
