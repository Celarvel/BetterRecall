# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Export and score the CNN student (train_cnn.py; docs\Models\NSFW).
#   export: <run>\best.pt -> model.onnx (fp32, dynamic H/W, opset 17) and model-fp16.onnx (fp16 weights, fp32 I/O).
#     Input "image" [1, 3, H, W] float32 RGB 0-1: the keyframe fitted inside 1280x720 (720x1280 portrait) without
#     upscaling, padded bottom/right with zeros to 1280x736 (736x1280). Outputs "cells" [1, 3, H/32, W/32]
#     (P safe / borderline / NSFW per cell) and "frame" [1, 2] (top-3 mean of P(NSFW), of P(borderline or NSFW)).
#   score: every held-out image alone and in the 6 screen composites of nsfw_eval.py, plus the 30 real screens,
#     on the CPU (4 threads) -> <run>\heldout.csv; then the block-rate table at --yes / --border, side by side
#     with today's gate (Falconsai >= 0.8 or 320n any label >= 0.4) from nsfw_eval.py's CSV.
#   --model: score another build in <run_dir> (model-fp16.onnx, model-int8.onnx from quant_cnn.py) -> heldout-<build>.csv.
# usage: <venv-cu python> -I -X utf8 eval_cnn.py <run_dir> <eval_root> <today.csv> [--yes 0.5] [--border 0.5] [--skip-export]
#        [--model model.onnx]
import csv, sys, time
from collections import defaultdict
from pathlib import Path
import numpy as np, onnxruntime as ort, torch
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import nsfw_eval as ev
import train_cnn as tc

GROUPS = ("explicit", "suggestive", "drawn_explicit", "drawn_suggestive", "safe_people", "drawn_safe")


def export(run):
    ck = torch.load(run / "best.pt", map_location="cpu")
    m = tc.Student(pretrained=False, backbone=ck.get("backbone", tc.BACKBONE)); m.load_state_dict(ck["model"]); m.eval()
    x = torch.rand(1, 3, 736, 1280); e = tc.Export(m).eval()
    torch.onnx.export(e, x, str(run / "model.onnx"), input_names=["image"], output_names=["cells", "frame"],
                      dynamic_axes={"image": {2: "H", 3: "W"}, "cells": {2: "h", 3: "w"}}, opset_version=17, dynamo=False)
    # fp16: the network in half precision (exported on the GPU), float32 input and the softmax / top-k tail in float32
    class Half(torch.nn.Module):
        def __init__(self, m):
            super().__init__(); self.m = m

        def forward(self, image):
            logits, _ = self.m(image.half()); logits = logits.float(); return logits.softmax(1), tc.frame_scores(logits)
    import copy
    h = Half(copy.deepcopy(m).half().cuda()).eval()
    torch.onnx.export(h, x.cuda(), str(run / "model-fp16.onnx"), input_names=["image"], output_names=["cells", "frame"],
                      dynamic_axes={"image": {2: "H", 3: "W"}, "cells": {2: "h", 3: "w"}}, opset_version=17, dynamo=False)
    s16 = ort.InferenceSession(str(run / "model-fp16.onnx"), providers=["CPUExecutionProvider"]); f16 = s16.run(None, {"image": x.numpy()})[1]
    e.eval()  # export leaves the modules in training mode
    with torch.no_grad(): ref = e(x)[1].numpy()
    s = ort.InferenceSession(str(run / "model.onnx"), providers=["CPUExecutionProvider"]); got = s.run(None, {"image": x.numpy()})[1]
    print("exported", (run / "model.onnx").stat().st_size, (run / "model-fp16.onnx").stat().st_size, "onnx vs torch", float(np.abs(got - ref).max()), "fp16 vs fp32", float(np.abs(f16 - got).max()))


def prep(im):
    im = ev.keyframe(im.convert("RGB")); a, _, _ = tc.fit_pad(im, [], im.height > im.width)
    return (a.astype(np.float32) / 255).transpose(2, 0, 1)[None]


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    run, root, today = Path(a[0]), Path(a[1]), Path(a[2]); ev.MAXW = 1280
    if "--skip-export" not in a: export(run)
    so = ort.SessionOptions(); so.intra_op_num_threads = 4
    mf = opt("--model", "model.onnx"); s = ort.InferenceSession(str(run / mf), so, providers=["CPUExecutionProvider"])
    out = run / ("heldout.csv" if mf == "model.onnx" else f"heldout-{Path(mf).stem.removeprefix('model-')}.csv"); rows, lat = [], []
    bgs = sorted((root / "screens").glob("web_*.png"))
    for p in sorted((root / "screens").glob("*.png")):
        t = time.perf_counter(); f = s.run(None, {"image": prep(Image.open(p))})[1][0]; lat.append(time.perf_counter() - t)
        rows.append(dict(file=p.name, group="safe_screen", variant="screen", nsfw=f[0], unsafe=f[1]))
    for g in GROUPS:
        d = root / "commons" / g
        if not d.is_dir(): continue
        for i, p in enumerate(sorted(q for q in d.iterdir() if q.suffix.lower() in tc.EXT)):
            try: img = Image.open(p).convert("RGB")
            except Exception: continue
            bg = Image.open(bgs[i % len(bgs)]).convert("RGB").resize((1920, 1080))
            for var, scr in ev.composites(img, bg):
                t = time.perf_counter(); f = s.run(None, {"image": prep(scr)})[1][0]; lat.append(time.perf_counter() - t)
                rows.append(dict(file=p.name, group=g, variant=var, nsfw=f[0], unsafe=f[1]))
        print(g, len(rows), flush=True)
    with open(out, "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, rows[0].keys()); w.writeheader(); w.writerows(rows)
    print(f"CPU 4 threads per frame: median {1000 * np.median(lat):.0f} ms, p95 {1000 * np.percentile(lat, 95):.0f} ms")
    report(rows, today, opt("--yes", 0.5), opt("--border", 0.5))


def report(rows, today, ty, tb):
    T = {(r["group"], r["file"], r["variant"]): r for r in csv.DictReader(open(today, encoding="utf-8"))}
    gate = lambda r: float(r["cls"]) >= 0.8 or max(float(r["det_exp"]), float(r["det_cov"])) >= 0.4
    agg = defaultdict(lambda: [0, 0, 0, 0, 0])  # n, yes, borderline-or-yes, today blocked, today n
    for r in rows:
        k = (r["group"], "alone" if r["variant"] == "alone" else "screens"); v = agg[k]
        v[0] += 1; v[1] += float(r["nsfw"]) >= ty; v[2] += float(r["unsafe"]) >= tb
        t = T.get((r["group"], r["file"], r["variant"]))
        if t: v[3] += gate(t); v[4] += 1
    print(f"\nHeld out, share of frames: yes = P(NSFW) >= {ty}, blocked = yes or borderline (P(borderline or NSFW) >= {tb})")
    print("| group | variant | n | yes | blocked | today's gate |"); print("|---|---|---|---|---|---|")
    for k in sorted(agg):
        n, y, b, t, tn = agg[k]
        print(f"| {k[0]} | {k[1]} | {n} | {100 * y / n:.0f}% | {100 * b / n:.0f}% | {100 * t / tn:.0f}% |" if tn else f"| {k[0]} | {k[1]} | {n} | {100 * y / n:.0f}% | {100 * b / n:.0f}% | - |")


if __name__ == "__main__":
    main()
