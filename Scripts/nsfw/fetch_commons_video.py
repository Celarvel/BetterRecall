# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# CNN filter 1.1: frames from explicit and suggestive videos on Wikimedia Commons (docs\Models\NSFW).
# Searches the GROUPS_V11 root categories of fetch_train_commons.py plus video categories for video files,
# with the same licence (no NC/ND), minors/naturism/family (BAD) and sculpture (SCULPT) filters on title and categories.
# Downloads a transcode of at most 720p into <tmp>, takes up to --frames evenly spaced frames (ffmpeg), drops dark,
# flat and near-duplicate frames, saves <out>\<group>\v<video>_<k>.jpg (at most 1280 px) and records licence and
# attribution per frame in manifest.csv. Frames of one video share the v<video> prefix. Resumable (titles in the
# manifest are skipped). Needs ffmpeg and ffprobe on PATH.
# usage: python -I -X utf8 fetch_commons_video.py <out_dir> <tmp_dir> <eval_manifest.csv> [--frames 8] [--target 3000]
import csv, json, re, subprocess, sys, time
from pathlib import Path
from PIL import Image, ImageStat
sys.path.insert(0, str(Path(__file__).resolve().parent))
from fetch_train_commons import BAD, GROUPS_V11, SCULPT, api, get

VIDEO_ROOTS = {
    "explicit": ["Videos of nude people", "Videos of sexual intercourse", "Videos of masturbation", "Pornographic videos",
                 "Nudity in videos", "Videos of nude women", "Videos of nude men", "Erotic videos", "Videos of oral sex"],
    "suggestive": ["Videos of people in underwear", "Videos of lingerie", "Striptease videos", "Videos of burlesque",
                   "Erotic dance videos", "Videos of pole dancing"],
}


def videos(cat):
    out, off = [], 0
    while off < 9950:
        j = api(dict(action="query", generator="search", gsrnamespace=6, gsrlimit=50, gsroffset=off,
                     gsrsearch=f'deepcat:"{cat}" filetype:video', prop="videoinfo|categories", cllimit="max",
                     clshow="!hidden", viprop="url|extmetadata|mime|derivatives|size"))
        for p in (j.get("query", {}).get("pages", {}) or {}).values():
            vi = (p.get("videoinfo") or [{}])[0]
            cats = " ".join(c["title"] for c in p.get("categories", []))
            text = p["title"] + " " + cats
            if BAD.search(text) or SCULPT.search(text): continue
            md = vi.get("extmetadata", {}); lic = md.get("LicenseShortName", {}).get("value", "")
            if not re.search(r"CC|Public domain|PD|CC0", lic, re.I) or re.search(r"NC|ND", lic): continue
            der = [d for d in vi.get("derivatives", []) if (d.get("height") or 9999) <= 720 and "video" in d.get("type", "")]
            der.sort(key=lambda d: d.get("height") or 0)
            src = der[-1]["src"] if der else (vi.get("url") if (vi.get("size") or 0) < 150e6 else None)
            if not src: continue
            out.append(dict(title=p["title"], url=src, licence=lic,
                            artist=re.sub("<[^>]+>", "", md.get("Artist", {}).get("value", ""))[:120],
                            page=vi.get("descriptionurl", ""), category=cat))
        if "gsroffset" not in j.get("continue", {}): break
        off = j["continue"]["gsroffset"]; time.sleep(0.5)
    return out


def dhash(im):
    a = list(im.convert("L").resize((9, 8)).getdata())
    return sum(1 << i for i in range(64) if a[i // 8 * 9 + i % 8] > a[i // 8 * 9 + i % 8 + 1])


def frames(video, tmp, n):
    try:
        dur = float(subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(video)],
                                   capture_output=True, text=True, timeout=120).stdout.strip() or 0)
    except Exception: return []
    if dur <= 0: return []
    for f in tmp.glob("f_*.jpg"): f.unlink()
    for k in range(n):  # one seek per frame: fast on long files
        t = dur * (k + 0.5) / n
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-ss", f"{t:.2f}", "-i", str(video), "-frames:v", "1", "-q:v", "2",
                        str(tmp / f"f_{k:02d}.jpg")], capture_output=True, timeout=180)
    keep, hashes = [], []
    for f in sorted(tmp.glob("f_*.jpg")):
        try: im = Image.open(f).convert("RGB")
        except Exception: continue
        st = ImageStat.Stat(im.convert("L"))
        if st.mean[0] < 20 or st.stddev[0] < 10 or min(im.size) < 200: continue  # dark, flat or tiny
        h = dhash(im)
        if any(bin(h ^ x).count("1") <= 8 for x in hashes): continue
        hashes.append(h); im.thumbnail((1280, 1280)); keep.append(im)
    return keep


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    out, tmp = Path(a[0]), Path(a[1]); out.mkdir(parents=True, exist_ok=True); tmp.mkdir(parents=True, exist_ok=True)
    nfr, target = opt("--frames", 8), opt("--target", 3000)
    seen = {r["title"] for r in csv.DictReader(open(a[2], encoding="utf-8"))}
    man = out / "manifest.csv"; fields = ["file", "group", "category", "title", "url", "licence", "artist", "page", "video"]
    rows = list(csv.DictReader(open(man, encoding="utf-8"))) if man.exists() else []
    done = {r["title"] for r in rows}; seen |= done
    nvid = len({r["video"] for r in rows})
    f = open(man, "a", newline="", encoding="utf-8"); w = csv.DictWriter(f, fieldnames=fields)
    if not rows: w.writeheader()
    for group in ("explicit", "suggestive"):
        (out / group).mkdir(exist_ok=True); have = sum(r["group"] == group for r in rows)
        for cat in VIDEO_ROOTS[group] + GROUPS_V11[group][0]:
            if have >= target: break
            got = 0
            for m in videos(cat):
                if have >= target: break
                if m["title"] in seen: continue
                seen.add(m["title"]); data = get(m["url"])
                if not data: continue
                v = tmp / ("video" + Path(m["url"].split("?")[0]).suffix); v.write_bytes(data)
                ims = frames(v, tmp, nfr); v.unlink(missing_ok=True)
                vid = f"v{nvid:05d}"; nvid += 1
                for k, im in enumerate(ims):
                    name = f"{group}/{vid}_{k:02d}.jpg"; im.save(out / name, quality=92)
                    w.writerow(dict(file=name, group=group, video=vid, **m)); have += 1; got += 1
                f.flush(); time.sleep(1.5)
            print(group, have, cat, got, "videos so far", nvid, flush=True)
    print("done", nvid, "videos")


if __name__ == "__main__":
    main()
