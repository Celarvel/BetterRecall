# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Image vectors of the evaluation-only images for NSFW head 1.2 (docs\Models\NSFW): a fixed random
# sample of the public benchmarks (600 per class of nsfw_detect, all 1,054 UnsafeBench Sexual images, 600 of NSFWDataset; every
# image alone) and the unseen sets of filter 1.1 (women, web pages, Commons and Danbooru drawings alone and on two screens).
# Never use these vectors for training. Images that are also in the 1.1 training data are skipped (--skip list.json).
# usage: python -I -X utf8 embed_eval12.py <data_root> <bench_root> <out.npz> --model <dir> --tokens 140 [--device 0] [--duty 1.0]
#        [--provider dml|cpu] [--shard 0/1] [--skip list.json] [--limit N]
import io, json, random, sys, time
from collections import defaultdict
from pathlib import Path
import numpy as np
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import bench_cnn as bn
import embed_vectors as emb
import nsfw_eval as ev

VAR = ("alone", "browser_half", "chat_thumb")


def jobs(D, B, skip):
    """(set, group, id, loader, background) for every evaluation image, in a fixed order."""
    J = lambda p: json.loads(Path(p).read_text(encoding="utf-8")); out = []; by = defaultdict(list); r = random.Random(12)
    raw = lambda b: (lambda: Image.open(io.BytesIO(b)))
    for name, path in (("nsfw_detect", next(B.glob("deepghs*/**/*.zip"))), ("unsafebench", B / "yiting__UnsafeBench/data"), ("nsfwdataset", B / "yiting__NSFWDataset/data/train-00000-of-00001.parquet")):
        for i, lab, b in bn.items(name, str(path)):
            if i in skip: continue
            by[(name, lab.get("cls") or (f"{lab['source']}/{lab['safety_label']}" if "source" in lab else "unsafe"))].append((i, b))
    for (n, g), v in sorted(by.items()):
        r.shuffle(v); out += [(n, g, i, raw(b), None) for i, b in (v if n == "unsafebench" else v[:600])]
    O = D / "fresh2"; opn = lambda p: (lambda: Image.open(p))
    sc = [O / "screens" / f for f in J(O / "screens_ok.json")]; T = [Path(p) for p in J(D / "round4/test_screens.json")]
    src = J(D / "cnn_sources_11.json"); v = set(random.Random(0).sample(range(len(src)), len(src) // 20))
    vd = random.Random(1).sample([p for k, (q, p) in enumerate(src) if k in v and q == "drawn_safe" and "/danbooru/" in p], 400)
    out += [("new", "pages", p.name, opn(p), None) for p in sc + T] + [("new", g, Path(p).name, opn(p), None) for g, p in J(D / "round2/fresh_test.json")]
    dr = [("commons", O / "drawings" / f) for f in J(O / "drawings_ok.json")] + [("danbooru", Path(p)) for p in vd]
    return out + [("new", s, p.name, opn(p), sc[i % len(sc)]) for i, (s, p) in enumerate(dr)]


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    skip = set(json.loads(Path(opt("--skip", "")).read_text(encoding="utf-8"))) if "--skip" in a else set()
    js = jobs(Path(a[0]), Path(a[1]), skip); m, n = opt("--shard", "0/1").split("/"); m = {int(x) for x in m.split(",")}
    js = [j for i, j in enumerate(js) if i % int(n) in m]; js = js[: opt("--limit", 0) or None]; print("jobs", len(js), flush=True)
    e = emb.Embedder(opt("--tokens", 140), opt("--threads", 6), opt("--model", "") or None); duty = opt("--duty", 1.0); X, M, t0, bad = [], [], time.time(), 0
    if opt("--provider", "dml") == "dml": e.use_dml(opt("--device", 0))
    for s, g, i, ld, bg in js:
        try: im = ld().convert("RGB")
        except Exception: bad += 1; continue
        ev.mem_guard()
        fr = [("alone", im)] if bg is None else [(v, q) for v, q in ev.composites(im, Image.open(bg).convert("RGB").resize((1920, 1080))) if v in VAR]
        for v, q in fr:
            X.append(e.paced(ev.keyframe(q.convert("RGB")), duty)); M.append((s, g, i, v))
            if len(X) % 500 == 0: print(len(X), f"{1000 * (time.time() - t0) / len(X):.0f} ms each", flush=True)
    np.savez(a[2], X=np.array(X, np.float32), meta=np.array(M)); print("done", len(X), "bad", bad)


if __name__ == "__main__":
    main()
