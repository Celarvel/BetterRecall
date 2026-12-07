# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Head training data (section 7.2 of docs\model-finetune-version1.md, section 18): BetterRecall image
# vectors (embed_vectors.Embedder, the worker's image path) of training sources placed on 1920x1080
# screens with the detector composites' layouts (build_composites.py), JPEG 35-95, keyframe cap 1280.
# Unlike the detector, every source counts, including explicit images without teacher boxes and
# drawn_explicit. Near-duplicates of held-out files are skipped. Shardable across processes
# (--shard 0,1/4 takes jobs whose index mod 4 is 0 or 1) and resumable (parts saved every 500; sources in
# any part are skipped). --duty 0.75 idles after each vector so the device is busy at most 75% of the time.
# usage: python -I -X utf8 embed_train.py <data_root> <eval_root> <out_dir> [--shard 0/1] [--provider cpu|dml]
#        [--device 0] [--duty 1.0] [--tokens 140] [--threads 6] [--seed 1] [--model <dir>] [--one]
# --model: an Embedding package folder (vision.onnx + text.onnx); default the installed model.
# --one: embed one of each source's PER screens (index fixed by the source path), the same screen the full run makes,
#   so vectors pair across precision builds and budgets.
import hashlib, io, random, sys, time
from pathlib import Path
import numpy as np
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import build_composites as bc
import embed_vectors as emb
import nsfw_eval as ev

EXT = (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif")
PER = {"explicit": 3, "suggestive": 3, "safe_people": 3, "neg": 2, "drawn_explicit": 2, "drawn_suggestive": 2, "drawn_safe": 2, "safe_screen": 1}
GROUPS = ("explicit", "suggestive", "safe_people", "drawn_explicit", "drawn_suggestive", "drawn_safe")


def sources(data):
    out = []
    for base in ("train", "commons", "openverse", "openimages"):  # openimages\<group>: relabelled by apply_review.py
        for g in GROUPS:
            d = data / base / g
            if d.is_dir(): out += [(g, p) for p in sorted(d.iterdir()) if p.suffix.lower() in EXT]
    out += [("neg", p) for p in sorted((data / "openimages" / "img").iterdir()) if p.suffix.lower() in EXT]
    out += [("safe_screen", p) for p in sorted((data / "bgs").rglob("*.png"))]
    return out


def screen(src, grp, rng, k):
    if grp == "safe_screen" or k == 0:
        c = src  # first copy: the image alone (or the background screen itself)
    else:
        names, weights = zip(*[v for v in bc.VARIANTS if v[0] != "alone"])
        c, _ = bc.FN[rng.choices(names, weights)[0]](src, [], bc.CTX, rng)
    buf = io.BytesIO(); c.convert("RGB").save(buf, "JPEG", quality=rng.randint(35, 95))
    return ev.keyframe(Image.open(io.BytesIO(buf.getvalue())).convert("RGB"))


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    data, evroot, out = Path(a[0]), Path(a[1]), Path(a[2]); out.mkdir(parents=True, exist_ok=True)
    sh = opt("--shard", "0/1"); mine, n_sh = sh.split("/"); mine = {int(x) for x in mine.split(",")}; n_sh = int(n_sh)
    tag = sh.replace("/", "of").replace(",", "-")
    e = emb.Embedder(opt("--tokens", 140), opt("--threads", 6), opt("--model", "") or None); duty = opt("--duty", 1.0); one = "--one" in a
    if opt("--provider", "cpu") == "dml": e.use_dml(opt("--device", 0))
    bgs = sorted((data / "bgs").rglob("*.png"))
    bc.init(bgs, [p for g, p in sources(data) if g in ("neg", "safe_people", "drawn_safe")][:2000])
    held = [bc.dhash(Image.open(p)) for g in GROUPS if (evroot / "commons" / g).is_dir()
            for p in (evroot / "commons" / g).iterdir() if p.suffix.lower() in EXT]
    jobs = [s for i, s in enumerate(sources(data)) if i % n_sh in mine]
    done = set()  # sources in any shard's parts, so a run can be re-sharded and still resume
    for f in sorted(out.glob("part_*.npz")):
        done |= {m[1] for m in np.load(f)["meta"]}
    X, meta, part, skip, t0, n = [], [], len(list(out.glob(f"part_{tag}_*.npz"))), 0, time.time(), 0
    for g, p in jobs:
        key = str(p).replace("\\", "/")
        if key in done: continue
        try: src = Image.open(p).convert("RGB")
        except Exception: continue
        h = bc.dhash(src)
        if g != "safe_screen" and any(bin(h ^ x).count("1") <= 6 for x in held): skip += 1; continue
        rng = random.Random(f"{key}|{opt('--seed', 1)}")
        ev.mem_guard()
        pick = int(hashlib.md5(key.encode()).hexdigest(), 16) % PER[g] if one else None
        for k in range(PER[g]):
            try: im = screen(src, g, rng, k)
            except Exception: continue
            if pick is not None and k != pick: continue  # still built, so the rng state matches the full run
            X.append(e.paced(im, duty)); meta.append((g, key, str(k))); n += 1
        if len(X) >= 500:
            np.savez(out / f"part_{tag}_{part:03d}.npz", X=np.array(X, np.float32), meta=np.array(meta)); part += 1; X, meta = [], []
            print(f"{n} vectors, {(time.time() - t0) / n * 1000:.0f} ms each, {skip} held-out dups skipped", flush=True)
    if X: np.savez(out / f"part_{tag}_{part:03d}.npz", X=np.array(X, np.float32), meta=np.array(meta))
    print("done", n, "skipped", skip, flush=True)


if __name__ == "__main__":
    main()
