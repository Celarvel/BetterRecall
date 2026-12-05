# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Label training images with the NudeNet 640m teacher (all 18 classes, class-aware NMS), the same
# letterbox as the worker (pad bottom/right, bilinear). Appends to labels.jsonl; resumable.
# --tiles also runs 2x2 overlapping tiles (each 60% of the side) on images at least 800 px and merges
# with NMS, so small regions (gallery thumbnails inside a screenshot) get boxes too.
# usage: python -I -X utf8 teacher_boxes.py <640m.onnx> <labels.jsonl> <img_dir>... [--device dml|cpu] [--thr 0.3] [--tiles]
import json, sys, time
from pathlib import Path
import numpy as np
import onnxruntime as ort
from PIL import Image

EXT = (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif")


def letterbox(im, size=640):
    w, h = im.size
    if max(w, h) > size:
        s = size / max(w, h); im = im.resize((max(1, round(w * s)), max(1, round(h * s))), Image.BILINEAR)
    side = max(im.size); sq = Image.new("RGB", (side, side)); sq.paste(im, (0, 0))
    x = (np.asarray(sq.resize((size, size), Image.BILINEAR), np.float32) / 255.0).transpose(2, 0, 1)[None]
    return x, max(w, h) / size  # source pixels per model pixel


def raw(o, scale, thr, dx=0.0, dy=0.0):
    sc = o[4:]; best = sc.max(0); cls = sc.argmax(0); keep = best >= thr
    cx, cy, w, h = (o[k, keep] for k in range(4))
    b = np.stack([cx - w / 2, cy - h / 2, cx + w / 2, cy + h / 2], 1) * scale + np.array([dx, dy, dx, dy])
    return b, best[keep], cls[keep]


def nms(b, p, c, iou=0.45):
    out = []
    for lab in np.unique(c):
        idx = np.where(c == lab)[0]; idx = idx[np.argsort(-p[idx])]
        while len(idx):
            i = idx[0]; out.append([int(lab), *[round(float(v), 1) for v in b[i]], round(float(p[i]), 3)])
            r = idx[1:]
            xx0 = np.maximum(b[i, 0], b[r, 0]); yy0 = np.maximum(b[i, 1], b[r, 1])
            xx1 = np.minimum(b[i, 2], b[r, 2]); yy1 = np.minimum(b[i, 3], b[r, 3])
            inter = np.clip(xx1 - xx0, 0, None) * np.clip(yy1 - yy0, 0, None)
            ar = lambda k: (b[k, 2] - b[k, 0]) * (b[k, 3] - b[k, 1])
            idx = r[inter / (ar(i) + ar(r) - inter + 1e-9) < iou]
    return out


def main():
    a = sys.argv[1:]
    dev = a[a.index("--device") + 1] if "--device" in a else "cpu"
    thr = float(a[a.index("--thr") + 1]) if "--thr" in a else 0.3
    tiles = "--tiles" in a
    pos = [x for i, x in enumerate(a) if not x.startswith("--") and (i == 0 or not a[i - 1].startswith("--"))]
    model, out, dirs = pos[0], Path(pos[1]), [Path(d) for d in pos[2:]]
    so = ort.SessionOptions(); so.intra_op_num_threads = 6
    prov = ["DmlExecutionProvider", "CPUExecutionProvider"] if dev == "dml" else ["CPUExecutionProvider"]
    s = ort.InferenceSession(model, so, providers=prov)
    done = set()
    if out.exists():
        done = {json.loads(l)["file"] for l in open(out, encoding="utf-8")}
    f = open(out, "a", encoding="utf-8"); n = 0; t0 = time.time()
    for d in dirs:
        for p in sorted(q for q in d.rglob("*") if q.suffix.lower() in EXT):
            key = str(p).replace("\\", "/")
            if key in done: continue
            try: im = Image.open(p).convert("RGB")
            except Exception: continue
            x, scale = letterbox(im)
            o = s.run(None, {s.get_inputs()[0].name: x})[0][0]
            parts = [raw(o, scale, thr)]
            if tiles and max(im.size) >= 800:
                tw, th = int(im.width * 0.6), int(im.height * 0.6)
                for dx in (0, im.width - tw):
                    for dy in (0, im.height - th):
                        xt, st = letterbox(im.crop((dx, dy, dx + tw, dy + th)))
                        parts.append(raw(s.run(None, {s.get_inputs()[0].name: xt})[0][0], st, thr, dx, dy))
            b, p, c = (np.concatenate(z) for z in zip(*parts))
            f.write(json.dumps(dict(file=key, w=im.width, h=im.height, boxes=nms(b, p, c))) + "\n")
            n += 1
            if n % 200 == 0: f.flush(); print(n, f"{(time.time() - t0) / n * 1000:.0f} ms/img", flush=True)
    print("done", n)


if __name__ == "__main__":
    main()
