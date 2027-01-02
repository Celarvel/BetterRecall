# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Label QA, pass 2 (drawn): rates every drawn source (training set and held-out eval) with the WD tagger v3
# (SmilingWolf/wd-eva02-large-tagger-v3, Apache-2.0; rating tags general / sensitive / questionable /
# explicit) and flags the ones whose folder label looks wrong or uncertain, for the user to check.
#   suggested: explicit -> drawn_explicit; questionable or sensitive -> drawn_suggestive (borderline);
#   general -> drawn_safe. Photos in a drawn folder (tags photo_(medium) / realistic / photorealistic) are
#   flagged as "photo?". Images carrying a tag from the local dataset-policy list (--policy, one tagger tag per
#   line, kept outside the repo) that are rated explicit or borderline are pre-set to "drop" and not shown.
#   Without the policy file the script stops (fail closed).
# Ratings are cached in <out>\drawn_signals.csv; the page saves decisions_drawn.json for apply_review.py.
# usage: python -I -X utf8 qa_drawn.py <data_root> <eval_root> <tagger_dir> <out_dir> [--policy <data_root>\policy_tags.txt] [--provider dml --device 0] [--duty 1.0] [--shard 0/2] [--danbooru]
# --danbooru: rate <data_root>\danbooru (the 1.1 Danbooru sets) instead; use another <out_dir>.
# Shards write their own drawn_signals_<k>of<n>.csv; a run without --shard after them builds the page from all caches.
import csv, json, sys, time
from pathlib import Path
import numpy as np, onnxruntime as ort
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import qa_people as qp

GROUPS = ("drawn_explicit", "drawn_safe")
RATINGS = ("general", "sensitive", "questionable", "explicit")
PHOTO = ("photo_(medium)", "realistic", "photorealistic")
RANK = {"drawn_safe": 0, "drawn_suggestive": 1, "drawn_explicit": 2}


def prep(im, size):
    im = im.convert("RGBA"); bg = Image.new("RGBA", im.size, (255, 255, 255, 255)); im = Image.alpha_composite(bg, im).convert("RGB")
    s = max(im.size); sq = Image.new("RGB", (s, s), (255, 255, 255)); sq.paste(im, ((s - im.width) // 2, (s - im.height) // 2))
    a = np.asarray(sq.resize((size, size), Image.BICUBIC), np.float32)[:, :, ::-1]  # RGB -> BGR, 0-255
    return np.ascontiguousarray(a)[None]


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    data, evroot, tdir, out = Path(a[0]), Path(a[1]), Path(a[2]), Path(a[3]); out.mkdir(parents=True, exist_ok=True)
    roots = (data / "danbooru",) if "--danbooru" in a else (data / "train", evroot / "commons")
    src = [(g, p) for root in roots for g in GROUPS if (root / g).is_dir()
           for p in sorted((root / g).iterdir()) if p.suffix.lower() in qp.EXT]
    tags = [r["name"] for r in csv.DictReader(open(tdir / "selected_tags.csv", encoding="utf-8"))]
    pol = Path(opt("--policy", str(data / "policy_tags.txt")))
    if not pol.is_file(): sys.exit(f"dataset policy tag list missing: {pol}")
    EXCL = [t.strip() for t in pol.read_text(encoding="utf-8").splitlines() if t.strip() and not t.startswith("#")]
    ri = [tags.index(r) for r in RATINGS]; ai = [tags.index(t) for t in EXCL if t in tags]; pi = [tags.index(t) for t in PHOTO if t in tags]
    sh = opt("--shard", "0/1"); mine, n_sh = int(sh.split("/")[0]), int(sh.split("/")[1])
    cache = out / ("drawn_signals.csv" if n_sh == 1 else f"drawn_signals_{mine}of{n_sh}.csv"); cols = ["file", "group"] + list(RATINGS) + ["x", "x_tag", "photo"]
    done = {r["file"]: r for f in out.glob("drawn_signals*.csv") for r in csv.DictReader(open(f, encoding="utf-8"))}
    todo = [(g, p) for i, (g, p) in enumerate(src) if i % n_sh == mine and qp.key(p) not in done]
    if todo:
        P = [("DmlExecutionProvider", {"device_id": opt("--device", 0)}), "CPUExecutionProvider"] if opt("--provider", "cpu") == "dml" else ["CPUExecutionProvider"]
        s = ort.InferenceSession(str(tdir / "model.onnx"), ort.SessionOptions(), providers=P)
        inp = s.get_inputs()[0]; size = inp.shape[1]
        with open(cache, "a", newline="", encoding="utf-8") as fh:
            w = csv.DictWriter(fh, cols)
            if fh.tell() == 0: w.writeheader()
            for i, (g, p) in enumerate(todo):
                k = qp.key(p)
                try: x = prep(Image.open(p), size)
                except Exception: continue
                t = time.time(); y = s.run(None, {inp.name: x})[0][0]; dt = time.time() - t
                if opt("--duty", 1.0) < 1.0: time.sleep(dt * (1 - opt("--duty", 1.0)) / opt("--duty", 1.0))
                ag = max(ai, key=lambda j: y[j]) if ai else 0
                r = dict(file=k, group=g, **{n: f"{y[j]:.4f}" for n, j in zip(RATINGS, ri)}, x=f"{y[ag]:.4f}", x_tag=tags[ag],
                         photo=f"{max(y[j] for j in pi):.4f}" if pi else "0")
                w.writerow(r); done[k] = r
                if i % 250 == 0: print(i, len(todo), flush=True)
                fh.flush()
    if n_sh > 1: print('shard done'); return
    rows, preset = [], {}
    for g, p in src:
        k = qp.key(p)
        if k not in done: continue
        d = done[k]; pr = {n: float(d[n]) for n in RATINGS}; top = max(pr, key=pr.get)
        sug = {"general": "drawn_safe", "sensitive": "drawn_suggestive", "questionable": "drawn_suggestive", "explicit": "drawn_explicit"}[top]
        xs, photo = float(d["x"]), float(d["photo"])
        sig = " ".join(f"{n[0].upper()} {pr[n]:.2f}" for n in RATINGS) + (f" | photo {photo:.2f}" if photo >= 0.5 else "")
        held = "/nsfw-eval/" in k
        rows.append(dict(file=k, group=g, suggest=sug, gap=abs(RANK[g] - RANK[sug]), top=pr[top], xs=xs, photo=photo, sig=("[eval] " if held else "") + sig,
                         excluded=xs >= 0.35 and sug != "drawn_safe", pr=pr))
    secs = []
    excl = [r for r in rows if r["excluded"]]
    for r in excl: preset[r["file"]] = "drop"  # not shown on the page; listed in policy_excluded.csv (path, score) only
    if excl:
        with open(out / "policy_excluded.csv", "w", newline="", encoding="utf-8") as fh:
            w = csv.writer(fh); w.writerow(["file", "group", "score"])
            for r in excl: w.writerow([r["file"], r["group"], f"{r['xs']:.3f}"])
    rest = [r for r in rows if not r["excluded"]]
    photos = sorted([r for r in rest if r["photo"] >= 0.5], key=lambda r: -r["photo"])
    if photos: secs.append(("looks like a photo, not a drawing", photos))
    rest = [r for r in rest if r["photo"] < 0.5]
    for g in GROUPS:
        for sug in ("drawn_explicit", "drawn_suggestive", "drawn_safe"):
            it = sorted([r for r in rest if r["group"] == g and r["suggest"] == sug and r["gap"] > 0], key=lambda r: -r["top"])
            if it: secs.append((f"labelled {g}, tagger says {sug}" + (" (far)" if abs(RANK[g] - RANK[sug]) == 2 else ""), it))
    qp.page(secs, out, "NSFW label QA, pass 2: drawn", "decisions_drawn", ["drawn_explicit", "drawn_suggestive", "drawn_safe"], preset,
            note=f"{len(excl)} drawings excluded by the dataset policy are not shown and are pre-set to drop (list: policy_excluded.csv)." if excl else "")
    print("sources", len(rows), "| policy-excluded (pre-set drop)", len(excl), "| photo?", len(photos),
          "|", {s[0]: len(s[1]) for s in secs})
    print("wrote", out / "decisions_drawn.html")


if __name__ == "__main__":
    main()
