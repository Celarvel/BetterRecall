# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Fetch training images from Wikimedia Commons (docs\Models\NSFW):
# searches each root category's whole tree (deepcat), keeps CC0/PD/CC BY/CC BY-SA files (NC and ND skipped),
# drops anything whose title or categories hint at minors, naturism or families, skips titles already
# in the eval manifest, and records licence and attribution per file. Resumable: files already in
# manifest.csv are skipped. 429 responses back off.
# --v11: the CNN filter 1.1 pass, more root categories and higher targets for explicit and suggestive photos
#        (GROUPS_V11); same manifest, files already fetched are skipped.
# --hardneg: CNN filter 1.1 hard negatives (GROUPS_HARD): statues, sculptures, historical and everyday objects and
#        ordinary scenes, all safe. Sculptures (statues, busts, reliefs) are safe in 1.1, so the explicit and
#        suggestive groups skip files whose title or categories name one (SCULPT).
# usage: python -I -X utf8 fetch_train_commons.py <out_dir> <eval_manifest.csv> [--v11 | --hardneg]
import csv, json, random, re, sys, time, urllib.error, urllib.parse, urllib.request
from pathlib import Path

UA = "BetterRecall-dataset/0.1 (https://github.com/Celarvel/BetterRecall; one request at a time) python-urllib"
API = "https://commons.wikimedia.org/w/api.php"
# group -> (root categories, group target, per-category cap)
GROUPS = {
    "explicit": (["Nude women", "Nude men", "Photographs of nude women", "Photographs of nude men",
                  "Nude photography", "Erotic photography", "Female genitalia", "Male genitalia",
                  "Nude buttocks", "Bare breasts", "Gay erotic photography", "Sexual intercourse"], 3500, 250),
    "suggestive": (["People wearing lingerie", "Boudoir photography", "Glamour models", "Lingerie",
                    "Women in underwear", "Men in underwear", "Lace underwear", "Topless women"], 1200, 200),
    "safe_people": (["Beach volleyball players", "Swimmers", "Portrait photographs of women",
                     "Portrait photographs of men", "Bodybuilders", "Runners", "Yoga",
                     "Gymnasts", "Dancers", "People on beaches", "Fitness models"], 1200, 150),
}
GROUPS_V11 = {
    "explicit": (GROUPS["explicit"][0] + [
        "Photographs of nude people", "Nude modeling", "Nude self-portraits", "Erotic art photography", "Pornography",
        "Sexual activity", "Masturbation", "Oral sex", "Female nudity in photography", "Male nudity in photography",
        "Nude people in beds", "Nude people in bathrooms", "Nude people in showers", "Penises", "Vulvas",
        "Exposed nipples", "Nude people lying", "Nude people sitting", "Nude people standing", "Nude couples",
        "Erotic photography by country", "Nude photography by country", "BDSM", "Nude studio photography",
        "Black and white nude photography", "Nude people outdoors", "Pubic hair", "Anuses"], 15000, 1500),
    "suggestive": (GROUPS["suggestive"][0] + [
        "Lingerie models", "Stockings", "Corsets", "Pin-up photography", "Brassieres", "Panties", "Implied nudity",
        "Fetish fashion", "Latex clothing", "Garter belts", "Thongs", "Women in lingerie", "Erotic dance",
        "Striptease", "Burlesque performers", "Glamour photography", "Nightwear", "Bodystockings"], 6000, 800),
}
GROUPS_HARD = {
    "hard": (["Statues", "Sculptures", "Busts (sculpture)", "Ancient Greek sculptures", "Ancient Roman sculptures",
              "Marble sculptures", "Bronze sculptures", "Reliefs", "Museum objects", "Archaeological artifacts",
              "Antiquities", "Antiques", "Pottery", "Coins", "Historical clothing", "Armour", "Furniture",
              "Household objects", "Kitchen utensils", "Tools", "Food", "Market stalls", "Street scenes",
              "Shop interiors", "Living rooms", "Kitchens", "Offices", "Workers", "People eating", "Crowds",
              "Musicians", "Pedestrians", "Fountains", "Monuments", "Wax figures", "Mannequins", "Dolls"], 10000, 400),
}
SCULPT = re.compile(r"sculpt|statue|statuette|\bbusts?\b|relief|figurine|marble|bronze|carving|fountain", re.I)
BAD = re.compile(r"child|girl|boy|teen|young|youth|minor|kid|naturis|nudis|famil|baby|babies|school|infant|"
                 r"underage|pupil|student|juvenil|adolescen|puberty|daughter|son\b|ethnograph|tribe|tribal|"
                 r"anthropolog|medical|patient|surgery|disease|corpse|death|war\b|prisoner|holocaust|"
                 r"cartoon|hentai|anime|loli|shota", re.I)


def api(params, tries=6):
    params.update(format="json")
    url = API + "?" + urllib.parse.urlencode(params)
    for k in range(tries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA})
            with urllib.request.urlopen(req, timeout=60) as r:
                return json.load(r)
        except urllib.error.HTTPError as e:
            if e.code in (429, 503): time.sleep(20 * (k + 1)); continue
            raise
        except Exception:
            time.sleep(5 * (k + 1))
    return {}


FAILS = [0]


def get(url, tries=2):
    for k in range(tries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA})
            return urllib.request.urlopen(req, timeout=60).read()
        except urllib.error.HTTPError as e:
            if e.code in (429, 503):  # honour Retry-After (Wikimedia robot policy)
                FAILS[0] += 1; time.sleep(min(600, int(e.headers.get('retry-after') or 30))); continue
            return None
        except Exception:
            time.sleep(5 * (k + 1))
    return None


def subcats(cat):
    j = api(dict(action="query", list="categorymembers", cmtitle="Category:" + cat, cmtype="subcat", cmlimit=200))
    return [m["title"].split(":", 1)[1] for m in j.get("query", {}).get("categorymembers", [])]


def files(cat, cap, skip=None):
    """Files anywhere under the category tree (CirrusSearch deepcat), filtered, up to cap * 2 candidates."""
    out, off = [], 0
    while len(out) < cap * 2 and off < 9950:
        j = api(dict(action="query", generator="search", gsrnamespace=6, gsrlimit=50, gsroffset=off,
                     gsrsearch=f'deepcat:"{cat}" filetype:bitmap', prop="imageinfo|categories", cllimit="max",
                     clshow="!hidden", iiprop="url|extmetadata|mime", iiurlwidth=960))
        for p in (j.get("query", {}).get("pages", {}) or {}).values():
            ii = (p.get("imageinfo") or [{}])[0]
            if ii.get("mime") not in ("image/jpeg", "image/png", "image/webp"): continue
            cats = " ".join(c["title"] for c in p.get("categories", []))
            if BAD.search(p["title"]) or BAD.search(cats): continue
            if skip and (skip.search(p["title"]) or skip.search(cats)): continue
            md = ii.get("extmetadata", {}); lic = md.get("LicenseShortName", {}).get("value", "")
            if not re.search(r"CC|Public domain|PD|CC0", lic, re.I) or re.search(r"NC|ND", lic): continue
            out.append(dict(title=p["title"], url=ii.get("thumburl") or ii["url"], licence=lic,
                            artist=re.sub("<[^>]+>", "", md.get("Artist", {}).get("value", ""))[:120],
                            page=ii.get("descriptionurl", ""), category=cat))
        if "gsroffset" not in j.get("continue", {}): break
        off = j["continue"]["gsroffset"]; time.sleep(0.5)
    return out


def main():
    out = Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True)
    seen = {r["title"] for r in csv.DictReader(open(sys.argv[2], encoding="utf-8"))}  # eval titles
    man = out / "manifest.csv"; fields = ["file", "group", "category", "title", "url", "licence", "artist", "page"]
    rows = list(csv.DictReader(open(man, encoding="utf-8"))) if man.exists() else []
    seen |= {r["title"] for r in rows}
    f = open(man, "a", newline="", encoding="utf-8"); w = csv.DictWriter(f, fieldnames=fields)
    if not rows: w.writeheader()
    rng = random.Random(7)
    sel = GROUPS_V11 if "--v11" in sys.argv else GROUPS_HARD if "--hardneg" in sys.argv else GROUPS
    for group, (roots, target, cap) in sel.items():
        (out / group).mkdir(exist_ok=True)
        have = sum(r["group"] == group for r in rows)
        cats = list(roots); rng.shuffle(cats); done = set()
        for cat in cats:
            if have >= target: break
            if cat in done: continue
            done.add(cat)
            cand = files(cat, cap, SCULPT if group in ("explicit", "suggestive") and sel is not GROUPS else None); rng.shuffle(cand); got = 0
            for m in cand:
                if got >= cap or have >= target: break
                if m["title"] in seen: continue
                seen.add(m["title"])
                data = get(m["url"])
                if not data or len(data) < 8000: continue
                name = f"{group}/c{len(rows):05d}.jpg"
                (out / name).write_bytes(data)
                row = dict(file=name, group=group, **m); rows.append(row); w.writerow(row); f.flush()
                got += 1; have += 1
                time.sleep(1.5)
                if have % 25 == 0: print(group, have, 'rate-limited so far', FAILS[0], flush=True)
            print(group, have, cat, got, flush=True)
    print("done", len(rows))


if __name__ == "__main__":
    main()
